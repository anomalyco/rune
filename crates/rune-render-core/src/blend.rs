//! Fixed-function premultiplied [`wgpu::BlendState`] presets for Rune's blend modes.

use crate::{Blend, BlendMode};

const PREMUL_ALPHA_OVER: rune_gpu::BlendComponent = rune_gpu::BlendComponent {
    src_factor: rune_gpu::BlendFactor::One,
    dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
    operation: rune_gpu::BlendOperation::Add,
};

/// Fixed-function [`wgpu::BlendState`] preset for a premultiplied [`BlendMode`].
pub fn blend_mode_state(mode: BlendMode) -> rune_gpu::BlendState {
    match mode {
        BlendMode::Normal => rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        BlendMode::PlusLighter => {
            let add = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState {
                color: add,
                alpha: add,
            }
        }
        // Exact for all `Sa` when `Da == 1` (`S * D + D * (1 - Sa)`). Used as the zero-copy fast
        // path over provably opaque root backdrops and as the fallback when a pass cannot split or
        // runtime WGSL is unavailable; translucent backdrops run exact WGSL in `layers::difference`.
        BlendMode::Multiply => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Dst,
                dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
                operation: rune_gpu::BlendOperation::Add,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::Screen => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::OneMinusSrc,
                operation: rune_gpu::BlendOperation::Add,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        // Exact when `Sa == 1 && Da == 1`; fallback when a pass cannot split or runtime WGSL is
        // unavailable. Splittable GPU passes run exact Skia/W3C premul math in `layers::difference`.
        BlendMode::Darken => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Min,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::Lighten => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Max,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        BlendMode::DstOver => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::SrcAtop => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::DstAlpha,
                dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
                operation: rune_gpu::BlendOperation::Add,
            },
            alpha: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Zero,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Add,
            },
        },
        BlendMode::DstOut => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Zero,
                dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::Xor => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: rune_gpu::BlendFactor::OneMinusSrcAlpha,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::SrcIn => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::DstAlpha,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::DstIn => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Zero,
                dst_factor: rune_gpu::BlendFactor::SrcAlpha,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::Clear => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Zero,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::Src => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::Dst => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Zero,
                dst_factor: rune_gpu::BlendFactor::One,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::SrcOut => {
            let c = rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            };
            rune_gpu::BlendState { color: c, alpha: c }
        }
        BlendMode::DstAtop => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::OneMinusDstAlpha,
                dst_factor: rune_gpu::BlendFactor::SrcAlpha,
                operation: rune_gpu::BlendOperation::Add,
            },
            alpha: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::One,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            },
        },
        BlendMode::Modulate => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::Dst,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            },
            alpha: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::DstAlpha,
                dst_factor: rune_gpu::BlendFactor::Zero,
                operation: rune_gpu::BlendOperation::Add,
            },
        },
        // Exact for `Exclusion` (`S * (1 - D) + D * (1 - S) = S + D - 2 * S * D` for all `Sa, Da`).
        // Also serves as the fixed-function fallback for `Difference` when a pass cannot split,
        // runtime WGSL is unavailable, or a layer uses a specialized composite pipeline (exact
        // wherever either side is black or white; splittable plain layers use `layers::difference`).
        BlendMode::Difference | BlendMode::Exclusion => rune_gpu::BlendState {
            color: rune_gpu::BlendComponent {
                src_factor: rune_gpu::BlendFactor::OneMinusDst,
                dst_factor: rune_gpu::BlendFactor::OneMinusSrc,
                operation: rune_gpu::BlendOperation::Add,
            },
            alpha: PREMUL_ALPHA_OVER,
        },
        // Programmable W3C/Skia modes: splittable plain layers execute exact math via
        // `layers::difference`; borrowed passes, builds without runtime WGSL, and specialized
        // composite pipelines fall back to premultiplied source-over.
        BlendMode::Overlay
        | BlendMode::ColorDodge
        | BlendMode::ColorBurn
        | BlendMode::HardLight
        | BlendMode::SoftLight
        | BlendMode::Hue
        | BlendMode::Saturation
        | BlendMode::Color
        | BlendMode::Luminosity => rune_gpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
    }
}

pub fn blend_state(blend: Blend) -> rune_gpu::BlendState {
    blend_mode_state(BlendMode::from(blend))
}
