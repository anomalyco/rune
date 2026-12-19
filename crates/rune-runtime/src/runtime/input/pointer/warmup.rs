//! Isolated idle-time warmup for Rune's touch, hit-test, selection-release, scroll, and desktop
//! pointer paths.
//!
//! On the web (`wasm32-unknown-unknown`), the first user touch after load otherwise triggers lazy
//! Wasm baseline compilation across the hit-grid builder, touch state machine, press/release
//! routing, selection release check, and scroll/pointer paths in a single blocking turn (~85 ms at
//! 4× CPU throttle). Stepping three tiny idle stages against a throwaway box-only scratch runtime
//! warms those code paths ahead of the first real interaction while retaining `0 B` once complete.

use std::hint::black_box;

use crate::el::{Drag, El, ScrollSpec, col, el};
use crate::runtime::shared_state::CoreSlot;
use crate::runtime::{AppRefMut, Cx, Env, RuntimeCore, RuntimeHooks, TouchPhase};
use crate::text::{FontConfig, TextSystem};

use super::super::hit::GRID_THRESHOLD;

const VIEWPORT: (f32, f32) = (240.0, 240.0);
const DRAG_HEIGHT: f32 = 40.0;
const LIST_HEIGHT: f32 = 200.0;
const ROW_HEIGHT: f32 = 12.0;
const SPACER_HEIGHT: f32 = 160.0;

/// Ordered idle-time warmup stages executed on [`InputWarmupScratch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WarmupStage {
    /// Stage 1: build the `240×240` box-only tree (`GRID_THRESHOLD` press targets + 1 drag
    /// target), dispatch `TouchPhase::Started`, trigger lazy spatial hit-grid construction, and
    /// enter `press_down`.
    TouchDownAndHit,
    /// Stage 2: dispatch `TouchPhase::Moved` and `TouchPhase::Ended` to exercise release routing,
    /// plain-tap selection fast-exit, tap tracking, and press action dispatch.
    TouchReleaseAndSelection,
    /// Stage 3: exercise touch pan/scroll, drag target motion, mouse wheel, fling, and desktop
    /// pointer hover/press/release before dropping the scratch runtime.
    ScrollAndDesktopPointer,
}

impl WarmupStage {
    /// First stage scheduled once a web bridge presents Frame 1.
    #[doc(hidden)] pub const FIRST: Self = Self::TouchDownAndHit;

    /// Next warmup stage, or `None` once the final stage finishes.
    #[inline]
    #[doc(hidden)] pub const fn next(self) -> Option<Self> {
        match self {
            Self::TouchDownAndHit => Some(Self::TouchReleaseAndSelection),
            Self::TouchReleaseAndSelection => Some(Self::ScrollAndDesktopPointer),
            Self::ScrollAndDesktopPointer => None,
        }
    }
}

#[derive(Default)]
struct WarmupState {
    presses: u64,
    drags: u64,
    digest: u64,
}

fn warmup_view(_: &WarmupState, _: &mut Cx<WarmupState>) -> El {
    let drag_bar = el()
        .key("drag")
        .size(VIEWPORT.0, DRAG_HEIGHT)
        .label("w")
        .on_drag(|s: &mut WarmupState, d: &mut Drag, _| {
            s.drags = s.drags.wrapping_add(1);
            let bits = (u64::from(d.dx.to_bits()) << 32) ^ u64::from(d.dy.to_bits());
            s.digest = s.digest.wrapping_add(bits.rotate_left(7));
        });

    let mut list = col()
        .key("list")
        .w_full()
        .h(LIST_HEIGHT)
        .scroll(ScrollSpec { stick_bottom: false });
    for i in 0..GRID_THRESHOLD {
        list = list.child(
            el().key(format!("t{i}"))
                .w_full()
                .h(ROW_HEIGHT)
                .label("w")
                .on_press(move |s: &mut WarmupState| {
                    s.presses = s.presses.wrapping_add(1);
                    s.digest = s.digest.wrapping_add((i as u64).wrapping_add(1));
                }),
        );
    }
    list = list.child(el().key("spacer").w_full().h(SPACER_HEIGHT));

    col().size(VIEWPORT.0, VIEWPORT.1).child(drag_bar).child(list)
}

/// Saves and restores thread-local `COMMITS` across scratch warmup operations so live runtimes
/// never observe a bumped [`crate::runtime_commit_generation`].
struct CommitsRestoreGuard {
    saved: u64,
}

impl CommitsRestoreGuard {
    #[inline]
    fn enter() -> Self {
        Self { saved: crate::runtime::cx::COMMITS.get() }
    }
}

impl Drop for CommitsRestoreGuard {
    fn drop(&mut self) {
        crate::runtime::cx::COMMITS.set(self.saved);
    }
}

fn with_isolated<R>(core: &mut RuntimeCore, f: impl FnOnce(&mut RuntimeCore) -> R) -> R {
    let _commits = CommitsRestoreGuard::enter();
    struct DetachOnDrop<'a>(&'a mut RuntimeCore);
    impl Drop for DetachOnDrop<'_> {
        fn drop(&mut self) {
            self.0.host.companion.detach_from_thread_runtimes();
        }
    }
    let guard = DetachOnDrop(core);
    f(guard.0)
}

/// Throwaway box-only scratch runtime used to warm input/hit/scroll Wasm paths on idle and then
/// dropped immediately (`0 B` retained). Stores [`RuntimeCore`] in a [`CoreSlot`] so dropping
/// the scratch runtime reuses the shared non-generic destructor instead of instantiating
/// `drop_in_place::<Runtime<WarmupState>>`.
#[doc(hidden)] pub struct InputWarmupScratch {
    core: CoreSlot,
    state: WarmupState,
    hooks: RuntimeHooks<WarmupState>,
    built: bool,
}

impl InputWarmupScratch {
    /// Creates an isolated scratch runtime with bundled and system fonts disabled, no headless
    /// foreground lease, and no global media resets.
    #[doc(hidden)] pub fn new() -> Self {
        let mut text = TextSystem::with_config(
            FontConfig::new().bundled_fonts(false).system_fonts(false),
        );
        text.set_respect_user_font_smoothing(false);
        let core = CoreSlot::new(RuntimeCore::new_scratch(VIEWPORT, Env::new(true, 1.0), text));
        Self {
            core,
            state: WarmupState::default(),
            hooks: RuntimeHooks::new(warmup_view),
            built: false,
        }
    }

    /// Runs one warmup stage through `std::hint::black_box` coordinates and returns a black-boxed
    /// digest so LTO cannot elide the exercised paths.
    #[doc(hidden)] pub fn run_stage(&mut self, stage: WarmupStage) -> u64 {
        let built = self.built;
        let state = &mut self.state;
        let hooks = &mut self.hooks;
        let out = with_isolated(&mut self.core, |core| {
            let mut app = AppRefMut {
                state,
                poll: None,
                on_key: None,
                hooks,
                state_mutated: None,
            };
            if !built {
                let _ = core.step_headless(&mut app, 0.0);
            }
            match stage {
                WarmupStage::TouchDownAndHit => {
                    let (x, y) = black_box((120.0_f32, DRAG_HEIGHT + ROW_HEIGHT * 0.5));
                    core.touch(&mut app, 1, TouchPhase::Started, x, y, 0.0);
                    let hits = core.hit.hits_len() as u64;
                    let hit_bytes = core.hit.retained_bytes() as u64;
                    let held = u64::from(core.pressing()) | (u64::from(core.touching()) << 1);
                    hits.wrapping_mul(31)
                        .wrapping_add(hit_bytes)
                        .wrapping_add(held)
                        .wrapping_add(app.state.digest)
                }
                WarmupStage::TouchReleaseAndSelection => {
                    let (x, y) = black_box((121.0_f32, DRAG_HEIGHT + ROW_HEIGHT * 0.5 + 1.0));
                    core.touch(&mut app, 1, TouchPhase::Moved, x, y, 0.016);
                    core.touch(&mut app, 1, TouchPhase::Ended, x, y, 0.032);
                    let _ = core.step_headless(&mut app, 1.0 / 60.0);
                    let held = u64::from(core.pressing()) | (u64::from(core.touching()) << 1);
                    app.state.presses.wrapping_mul(17).wrapping_add(held).wrapping_add(app.state.digest)
                }
                WarmupStage::ScrollAndDesktopPointer => {
                    let (sx, sy0) = black_box((120.0_f32, 180.0_f32));
                    let sy1 = black_box(150.0_f32);
                    let sy2 = black_box(110.0_f32);
                    core.touch(&mut app, 2, TouchPhase::Started, sx, sy0, 0.10);
                    core.touch(&mut app, 2, TouchPhase::Moved, sx, sy1, 0.11);
                    core.touch(&mut app, 2, TouchPhase::Moved, sx, sy2, 0.12);
                    core.touch(&mut app, 2, TouchPhase::Ended, sx, sy2, 0.13);
                    let _ = core.step_headless(&mut app, 1.0 / 60.0);

                    let (dx0, dy) = black_box((40.0_f32, DRAG_HEIGHT * 0.5));
                    let dx1 = black_box(80.0_f32);
                    core.touch(&mut app, 3, TouchPhase::Started, dx0, dy, 0.20);
                    core.touch(&mut app, 3, TouchPhase::Moved, dx1, dy, 0.21);
                    core.touch(&mut app, 3, TouchPhase::Ended, dx1, dy, 0.22);
                    let _ = core.step_headless(&mut app, 1.0 / 60.0);

                    let (wx, wy, wdy, vel) = black_box((120.0_f32, 140.0_f32, -24.0_f32, 120.0_f32));
                    core.wheel(wx, wy, wdy);
                    core.fling(wx, wy, vel);
                    let _ = core.step_headless(&mut app, 1.0 / 60.0);

                    let (px, py) = black_box((120.0_f32, DRAG_HEIGHT + ROW_HEIGHT * 1.5));
                    let (px1, py1) = black_box((121.0_f32, DRAG_HEIGHT + ROW_HEIGHT * 1.5));
                    core.pointer_move(&app, px, py);
                    core.pointer_down(&mut app, px, py);
                    core.pointer_move(&app, px1, py1);
                    core.pointer_up(&app, px1, py1);
                    core.pointer_leave();
                    let _ = core.step_headless(&mut app, 1.0 / 60.0);

                    let scroll_bits = core
                        .scroll_offset_f64("list")
                        .map_or(0, |(ox, oy)| ox.to_bits() ^ oy.to_bits());
                    app.state
                        .presses
                        .wrapping_add(app.state.drags.wrapping_mul(13))
                        .wrapping_add(scroll_bits)
                        .wrapping_add(app.state.digest)
                }
            }
        });
        self.built = true;
        black_box(out)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn hits_grid_rebuilds(&self) -> usize {
        self.core.hit.hits_grid_rebuilds()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn hits_len(&self) -> usize {
        self.core.hit.hits_len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn pressing(&self) -> bool {
        self.core.pressing()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn touching(&self) -> bool {
        self.core.touching()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn presses(&self) -> u64 {
        self.state.presses
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn drags(&self) -> u64 {
        self.state.drags
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn scroll_y(&self) -> f64 {
        self.core.scroll_offset_f64("list").map_or(0.0, |(_, y)| y)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn core(&self) -> &RuntimeCore {
        &self.core
    }
}
