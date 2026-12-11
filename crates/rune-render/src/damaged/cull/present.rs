//! Present-baseline tracking for whole-drawn backdrop-effect frames.

use super::{Instance, Kind, effect_pixel_bounds, rect_empty};

/// Whether `effects` contains at least one `El::effect_backdrop(true)` slot (`Kind::Effect` with
/// `params[0] != 0.0`) and every such slot's bounds are either empty or completely contained within
/// at least one `present` rect. Disjoint slots are rejected because `EffectSite::backdrop` exposes
/// a viewport-sized copy that shaders (such as frosted glass blur) may sample outside the slot's
/// own bleed bounds.
#[cfg(not(target_arch = "wasm32"))]
pub fn backdrop_effects_fit_present(effects: &[(u32, Instance)], present: &[[i32; 4]], size: (u32, u32)) -> bool {
    if present.is_empty() || size.0 == 0 || size.1 == 0 {
        return false;
    }
    let (w, h) = (size.0 as i32, size.1 as i32);
    let mut has_backdrop_effect = false;
    for (_, inst) in effects {
        if inst.kind() != Some(Kind::Effect) || inst.params[0] == 0.0 {
            continue;
        }
        has_backdrop_effect = true;
        let b = effect_pixel_bounds(inst, w, h);
        if rect_empty(&b) {
            continue;
        }
        let contained = present.iter().any(|r| r[0] <= b[0] && r[1] <= b[1] && b[2] <= r[2] && b[3] <= r[3]);
        if !contained {
            return false;
        }
    }
    has_backdrop_effect
}

/// Whether the previous presented frame's pixels are a clean baseline for dirty-rect present on
/// whole-drawn `El::effect_backdrop(true)` fallbacks, paired with whether the current frame took
/// a matching hooked draw (`draw_with` / `draw_with_backdrop`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PresentBaseline {
    /// Previous frame was not a clean Rune-only baseline; this frame must present whole.
    #[default]
    Stale,
    /// Previous frame was stale, and this frame took a matching hooked draw (may promote to `Clean`).
    StaleHooked,
    /// Previous frame was a clean baseline; this frame has not yet taken a matching hooked draw.
    Clean,
    /// Previous frame was a clean baseline and this frame took a matching hooked draw.
    CleanHooked,
}

#[cfg(not(target_arch = "wasm32"))]
impl PresentBaseline {
    pub fn begin_frame(&mut self) {
        *self = match *self {
            Self::Stale | Self::StaleHooked => Self::Stale,
            Self::Clean | Self::CleanHooked => Self::Clean,
        };
    }

    pub fn mark_hooked(&mut self) {
        *self = match *self {
            Self::Stale | Self::StaleHooked => Self::StaleHooked,
            Self::Clean | Self::CleanHooked => Self::CleanHooked,
        };
    }

    pub fn can_present_partial(self) -> bool {
        self == Self::CleanHooked
    }

    pub fn finish_frame(&mut self, drawn_ok: bool, clean_effect: bool) {
        let hooked = matches!(*self, Self::StaleHooked | Self::CleanHooked);
        *self = if drawn_ok || (hooked && clean_effect) { Self::Clean } else { Self::Stale };
    }
}
