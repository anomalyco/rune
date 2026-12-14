//! Which [`FontSmoothing`] modes this machine draws as named: DirectWrite and ClearType need
//! Windows, the modes drawn from outlines need the renderer's Windfoil shader, which a renderer
//! reports when it builds or fails to build it (`note_outlines`), and subpixel text needs
//! dual-source blending (`note_dual_source`). An app's setting lists every mode with this.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};

use super::coretext_match::FontSmoothing;
use crate::outline::Support as Outlines;

/// Whether `mode` draws as named here.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothingSupport {
    Yes,
    /// It draws, as the reason says, not quite as named.
    Fallback(&'static str),
    /// It can't draw here: the reason, in a line.
    No(&'static str),
}

/// What the last renderer said about outline glyphs: 0 nothing yet, 1 drawn, 2 unavailable.
static OUTLINES: AtomicU8 = AtomicU8::new(0);

/// Whether the GPU blends by a second fragment output: 0 nothing yet, 1 yes, 2 no.
static DUAL: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static DUAL_THREAD_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

fn dual_override() -> Option<bool> {
    DUAL_THREAD_OVERRIDE.with(Cell::get)
}

/// Overrides dual-source blending support on the current thread for the duration of `f`,
/// restoring the prior override even if `f` panics.
#[doc(hidden)]
pub fn with_dual_source_for_test<R>(yes: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            DUAL_THREAD_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let prev = DUAL_THREAD_OVERRIDE.with(|cell| cell.replace(Some(yes)));
    let _reset = Reset(prev);
    f()
}

/// Records whether a renderer's device can blend subpixel text (`DUAL_SOURCE_BLENDING`, and its
/// pipeline built).
#[doc(hidden)]
pub fn note_dual_source(yes: bool) {
    DUAL.store(if yes { 1 } else { 2 }, Ordering::Relaxed);
}

/// Whether subpixel text can draw: outline mask fills are backed (`Drawn` or CPU `MasksOnly`)
/// and dual-source blending is supported.
pub(crate) fn lcd_ok(outlines: Outlines) -> bool {
    let dual = dual_override().unwrap_or_else(|| DUAL.load(Ordering::Relaxed) == 1);
    outlines.queues_fills() && dual
}

/// Records what a GPU renderer can do with outlines, for [`FontSmoothing::support`].
/// `MasksOnly` comes from the CPU painter and leaves GPU shader status untouched.
pub(crate) fn note_outlines(support: Outlines) {
    let value = match support {
        Outlines::Untried => 0,
        Outlines::Drawn => 1,
        Outlines::Unavailable => 2,
        Outlines::MasksOnly => return,
    };
    OUTLINES.store(value, Ordering::Relaxed);
}

impl FontSmoothing {
    /// Every mode, in the order a setting lists them.
    pub const ALL: [FontSmoothing; 10] = [
        FontSmoothing::Windfoil,
        FontSmoothing::WindfoilChromium,
        FontSmoothing::Slug,
        FontSmoothing::WindfoilRgb,
        FontSmoothing::HintedGpu,
        FontSmoothing::Hinted,
        FontSmoothing::DirectWrite,
        FontSmoothing::ClearType,
        FontSmoothing::On,
        FontSmoothing::Off,
    ];

    /// Whether this machine draws `self` as named, and if not, why in a line.
    pub fn support(self) -> SmoothingSupport {
        let outlines_out = OUTLINES.load(Ordering::Relaxed) == 2;
        let no_dual = match dual_override() {
            Some(yes) => !yes,
            None => DUAL.load(Ordering::Relaxed) == 2,
        };
        match self {
            FontSmoothing::DirectWrite if !cfg!(target_os = "windows") => SmoothingSupport::No("DirectWrite is Windows only"),
            FontSmoothing::ClearType if !cfg!(target_os = "windows") => SmoothingSupport::No("ClearType is Windows only"),
            FontSmoothing::WindfoilRgb | FontSmoothing::ClearType if no_dual || outlines_out => {
                SmoothingSupport::Fallback("This GPU can't blend subpixel text (dual-source blending), so it draws grayscale")
            }
            FontSmoothing::Slug if outlines_out => SmoothingSupport::No("Slug draws on the GPU, and this renderer can't build its shader"),
            _ if outlines_out && self.look().is_some() => {
                SmoothingSupport::Fallback("This renderer can't build the outline shader: the CPU fills the same coverage, and moving text scales its masks")
            }
            _ => SmoothingSupport::Yes,
        }
    }
}
