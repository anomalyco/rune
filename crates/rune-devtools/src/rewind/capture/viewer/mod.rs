//! Offline visual `.runecap` v1 time-travel frame viewer and suspicious-frame inspector.
//!
//! Decodes any saved `.runecap` v1 bundle offline through the canonical bounded decoder (16 MiB
//! ceiling, header/count/flag/BLAKE3 validation), jumps automatically to the earliest suspicious
//! frame (`first_bad_frame` geometry jump, active frame-interval spike, or perf observation),
//! reconstructs frames via byte-bounded checkpoints, and renders an interactive 3-pane Rune UI:
//! - Scaled captured geometry stage with element boxes, before-ghosts, motion trails, and click
//!   hit-testing (clearly distinguishing recorded box overlap from pixel-paint blame)
//! - 240 Hz frame-interval spike histogram and geometry activity scrub bar
//! - 3-tab inspector for per-frame element deltas (`dx`, `dy`, `dw`, `dh`, `Δopacity`),
//!   freeze-time semantic snapshots + incremental `semantic_deltas`, and diagnostics/omissions
//!
//! All analysis, state transitions, and view construction are pure Rust with zero `std::fs`
//! dependencies so the viewer builds identically on desktop and `wasm32`.

#[doc(hidden)] pub mod analysis;
#[doc(hidden)] pub mod index;
#[doc(hidden)] pub mod inspector_view;
#[doc(hidden)] pub mod machine;
#[doc(hidden)] pub mod stage_view;
#[doc(hidden)] pub mod timeline_view;


pub use analysis::{
    CaptureAnalysis, DEFAULT_CHECKPOINT_STRIDE, DeltaKind, ElementDelta, ElementState,
    InitialFocus, MAX_CHECKPOINT_BYTES, StageTransform, SuspiciousFrame, SuspiciousKind,
    TrailSample, shot_from_q5, shot_from_semantic,
};
pub use machine::{
    InspectorTab, LoadedViewer, PlaybackCadence, PlaybackState, ViewerEffect, ViewerEvent,
    ViewerState, step,
};

use crate::edit::{Key, KeyEvent};
use crate::el::Phase;
use crate::machine::{Effects, Seq};
use crate::tok::{self, radius, type_};
use crate::{Color, El, Tx, col, row, spacer, text};

use super::Runecap;
use stage_view::{jump_color, moved_color, selected_color};
use timeline_view::small_btn;

/// Embeddable offline `.runecap` v1 visual viewer state + explicit state machine driver.
#[derive(Clone, Debug, Default)]
pub struct CaptureViewer {
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub state: ViewerState,
}

impl CaptureViewer {
    /// Creates an empty viewer waiting for a `.runecap` bundle.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a viewer initialized by decoding untrusted `.runecap` v1 bytes through the
    /// canonical 16 MiB bounded decoder. On decode failure, enters [`ViewerState::Error`].
    pub fn from_bytes(bytes: Vec<u8>, source_label: Option<String>) -> Self {
        let mut viewer = Self::new();
        let _ = viewer.dispatch(
            ViewerEvent::LoadBytes {
                source_label,
                bytes,
            },
            None,
        );
        viewer
    }

    /// Creates a viewer from an already-decoded [`Runecap`].
    pub fn from_runecap(runecap: Runecap, source_label: Option<String>) -> Self {
        let mut viewer = Self::new();
        let _ = viewer.dispatch(
            ViewerEvent::LoadRunecap {
                source_label,
                runecap: Box::new(runecap),
            },
            None,
        );
        viewer
    }

    #[inline]
    pub fn state(&self) -> &ViewerState {
        &self.state
    }

    /// Returns the loaded viewer state when a valid capture is open.
    pub fn loaded(&self) -> Option<&LoadedViewer> {
        match &self.state {
            ViewerState::Loaded(v) => Some(v),
            ViewerState::Empty | ViewerState::Error { .. } => None,
        }
    }

    /// Loads untrusted `.runecap` v1 bytes (bounded decode, automatic jump to first suspicious
    /// frame).
    pub fn load_bytes(
        &mut self,
        bytes: Vec<u8>,
        source_label: Option<String>,
        tx: Option<&mut Tx>,
    ) {
        let _ = self.dispatch(
            ViewerEvent::LoadBytes {
                source_label,
                bytes,
            },
            tx,
        );
    }

    /// Loads an already-decoded [`Runecap`].
    pub fn load_runecap(
        &mut self,
        runecap: Runecap,
        source_label: Option<String>,
        tx: Option<&mut Tx>,
    ) {
        let _ = self.dispatch(
            ViewerEvent::LoadRunecap {
                source_label,
                runecap: Box::new(runecap),
            },
            tx,
        );
    }

    /// Records a file-read error (for example an oversized or unreadable `.runecap` file).
    pub fn set_error(&mut self, message: impl Into<String>, source_label: Option<String>) {
        let _ = self.dispatch(
            ViewerEvent::LoadError {
                source_label,
                message: message.into(),
            },
            None,
        );
    }

    /// Runs one event through the explicit state machine and executes any returned effects
    /// (`Tx::wake_at`). Returns `true` when visible state changed.
    pub fn dispatch(&mut self, event: ViewerEvent, mut tx: Option<&mut Tx>) -> bool {
        let effects: Effects<ViewerEffect> = step(&mut self.seq, &mut self.state, event);
        let mut redraw = false;
        for effect in effects {
            match effect {
                ViewerEffect::WakeAt(due) => {
                    if let Some(tx) = tx.as_deref_mut() {
                        tx.wake_at(due);
                    }
                }
                ViewerEffect::Redraw => redraw = true,
            }
        }
        redraw
    }

    /// Call from [`crate::AppSpec::poll`] to advance timer-driven playback at the active cadence
    /// (up to 240 Hz). Returns `true` only when the visible frame changed.
    pub fn poll(&mut self, now: f64, tx: &mut Tx) -> bool {
        let due = match &self.state {
            ViewerState::Loaded(v) => match v.playback {
                PlaybackState::Playing {
                    attempt, next_due, ..
                } if now >= next_due => Some(attempt),
                _ => None,
            },
            _ => None,
        };
        let Some(attempt) = due else {
            return false;
        };
        self.dispatch(ViewerEvent::TimerDue { attempt, now }, Some(tx))
    }

    /// Routes keyboard shortcuts (`Space` play/pause, `←`/`→` step, `Alt+←`/`→` next/prev
    /// suspicious frame, `Home`/`End` bounds, `J` first suspicious frame, `1`/`2`/`3` inspector
    /// tabs, `T` trails, `U` unchanged boxes, `C` cadence, `Tab` cycle overlap, `Esc` clear).
    pub fn key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let ViewerState::Loaded(loaded) = &self.state else {
            return false;
        };
        let last_frame = loaded.analysis.retained_frame_count().saturating_sub(1);
        let event = match &ev.key {
            Key::Left if ev.mods.alt => ViewerEvent::JumpNextSuspicious(-1),
            Key::Right if ev.mods.alt => ViewerEvent::JumpNextSuspicious(1),
            Key::Left => ViewerEvent::StepFrame(-1),
            Key::Right => ViewerEvent::StepFrame(1),
            Key::Home => ViewerEvent::SeekFrame(0),
            Key::End => ViewerEvent::SeekFrame(last_frame),
            Key::Tab => ViewerEvent::CycleOverlap,
            Key::Escape => ViewerEvent::ClearSelection,
            Key::Text(s) => match s.as_str() {
                " " => ViewerEvent::TogglePlay { now: tx.clock() },
                "j" | "J" => ViewerEvent::JumpFirstSuspicious,
                "1" => ViewerEvent::SetTab(InspectorTab::Deltas),
                "2" => ViewerEvent::SetTab(InspectorTab::Semantics),
                "3" => ViewerEvent::SetTab(InspectorTab::Diagnostics),
                "t" | "T" => ViewerEvent::ToggleTrails,
                "u" | "U" => ViewerEvent::ToggleUnchanged,
                "c" | "C" => ViewerEvent::CycleCadence { now: tx.clock() },
                _ => return false,
            },
            _ => return false,
        };
        let _ = self.dispatch(event, Some(tx));
        true
    }

    /// Renders the complete 3-pane offline `.runecap` viewer widget.
    #[inline]
    pub fn view<S: 'static>(&self, lens: fn(&mut S) -> &mut CaptureViewer) -> El {
        let actions = ViewerActions {
            stage_click: &|e| {
                e.on_drag(move |s: &mut S, d: &mut crate::Drag, tx: &mut Tx| {
                    if d.phase == Phase::Down {
                        lens(s).dispatch(
                            ViewerEvent::StageClick {
                                x: d.x,
                                y: d.y,
                                stage_w: d.w,
                                stage_h: d.h,
                            },
                            Some(tx),
                        );
                    }
                })
            },
            scrub_drag: &|e| {
                e.on_drag(move |s: &mut S, d: &mut crate::Drag, tx: &mut Tx| {
                    if d.phase == Phase::Up {
                        return;
                    }
                    let viewer = lens(s);
                    let count = viewer
                        .loaded()
                        .map_or(0, |v| v.analysis.retained_frame_count());
                    if count == 0 {
                        return;
                    }
                    let k = ((d.x / d.w.max(1.0)).clamp(0.0, 1.0) * count as f32) as usize;
                    viewer.dispatch(ViewerEvent::SeekFrame(k.min(count - 1)), Some(tx));
                })
            },
            toggle_play: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::TogglePlay { now: tx.clock() }, Some(tx));
                })
            },
            step_prev: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::StepFrame(-1), Some(tx));
                })
            },
            step_next: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::StepFrame(1), Some(tx));
                })
            },
            cycle_cadence: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::CycleCadence { now: tx.clock() }, Some(tx));
                })
            },
            jump_first_suspicious: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::JumpFirstSuspicious, Some(tx));
                })
            },
            jump_prev_suspicious: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::JumpNextSuspicious(-1), Some(tx));
                })
            },
            jump_next_suspicious: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::JumpNextSuspicious(1), Some(tx));
                })
            },
            toggle_trails: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::ToggleTrails, Some(tx));
                })
            },
            toggle_unchanged: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::ToggleUnchanged, Some(tx));
                })
            },
            cycle_overlap: &|e| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::CycleOverlap, Some(tx));
                })
            },
            select_element: &|e, id| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::SelectElement(id), Some(tx));
                })
            },
            set_tab: &|e, tab| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::SetTab(tab), Some(tx));
                })
            },
            select_semantic_delta: &|e, idx| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::SelectSemanticDelta(idx), Some(tx));
                })
            },
            seek_frame: &|e, frame| {
                e.on_press(move |s: &mut S, tx: &mut Tx| {
                    lens(s).dispatch(ViewerEvent::SeekFrame(frame), Some(tx));
                })
            },
        };
        self.view_inner(&actions)
    }

    #[doc(hidden)] pub fn view_inner(&self, actions: &ViewerActions<'_>) -> El {
        let t = tok::theme(true);
        match &self.state {
            ViewerState::Empty => col()
                .key("runecap-viewer-empty")
                .w_full()
                .h_full()
                .center()
                .gap(8.0)
                .fill(t.bg)
                .child(
                    text("Offline .runecap Time-Travel Viewer")
                        .font(type_::TITLE)
                        .color(t.text),
                )
                .child(
                    text("Open a saved .runecap v1 file to jump to its first suspicious frame and inspect geometry deltas & semantics.")
                        .font(type_::BODY)
                        .color(t.text_secondary),
                ),
            ViewerState::Error {
                source_label,
                message,
            } => col()
                .key("runecap-viewer-error")
                .w_full()
                .h_full()
                .center()
                .gap(8.0)
                .px(24.0)
                .fill(t.bg)
                .child(
                    text("Failed to open .runecap bundle")
                        .font(type_::TITLE)
                        .color(jump_color()),
                )
                .child(
                    text(source_label.as_deref().unwrap_or("<in-memory capture>"))
                        .font(type_::MONO_CAPTION.mono())
                        .color(t.text_secondary),
                )
                .child(text(message.as_str()).font(type_::BODY).color(t.text).wrap()),
            ViewerState::Loaded(loaded) => {
                let deltas = loaded.cached_deltas();
                col()
                    .key("runecap-viewer-root")
                    .w_full()
                    .h_full()
                    .min_h(0.0)
                    .fill(t.bg)
                    .child(top_bar(loaded, actions))
                    .child(
                        row()
                            .key("runecap-viewer-main")
                            .grow(1.0)
                            .w_full()
                            .min_h(0.0)
                            .child(stage_view::stage_panel(loaded, deltas, actions))
                            .child(inspector_view::inspector_panel(loaded, deltas, actions)),
                    )
                    .child(timeline_view::timeline_panel(loaded, actions))
            }
        }
    }
}

#[doc(hidden)] pub fn top_bar(loaded: &LoadedViewer, actions: &ViewerActions<'_>) -> El {
    let t = tok::theme(true);
    let analysis = &loaded.analysis;
    let cap = analysis.runecap();
    let title = loaded.source_label.as_deref().unwrap_or("capture.runecap");

    let mut bar = row()
        .key("runecap-topbar")
        .w_full()
        .h(38.0)
        .px(12.0)
        .center_y()
        .gap(8.0)
        .fill(t.bg)
        .border(0.5, t.separator)
        .child(text(title).font(type_::TITLE).color(t.text))
        .child(pill(
            if cap.privacy.is_strict() {
                "strict"
            } else {
                "allowlist"
            },
            selected_color(),
        ));

    if cap.truncation.truncated {
        bar = bar.child(pill("truncated", moved_color()));
    }

    if let Some(target) = &analysis.initial_focus().target {
        let jump_label = if analysis.initial_focus().geometry_gap {
            format!("First bad #{} (gap)", target.observed_frame)
        } else {
            format!("First bad #{}", target.observed_frame)
        };
        bar = bar
            .child((actions.jump_first_suspicious)(small_btn(
                "runecap-jump-first",
                &jump_label,
                true,
            )))
            .child((actions.jump_prev_suspicious)(small_btn(
                "runecap-susp-prev",
                "Prev bad",
                false,
            )))
            .child((actions.jump_next_suspicious)(small_btn(
                "runecap-susp-next",
                "Next bad",
                false,
            )));
    }

    bar.child(spacer())
        .child((actions.toggle_trails)(small_btn(
            "runecap-toggle-trails",
            "Trails",
            loaded.show_trails,
        )))
        .child((actions.toggle_unchanged)(small_btn(
            "runecap-toggle-unchanged",
            "All boxes",
            loaded.show_unchanged,
        )))
}

#[doc(hidden)] pub fn pill(label: &str, accent: Color) -> El {
    row()
        .h(18.0)
        .px(6.0)
        .center_y()
        .radius(radius::SM)
        .fill(accent.alpha(0.16))
        .border(0.5, accent.alpha(0.55))
        .child(text(label).font(type_::MONO_CAPTION.mono()).color(accent))
}

/// Type-erased event-handler binders passed from [`CaptureViewer::view`] into non-generic UI helpers.
#[doc(hidden)] pub struct ViewerActions<'a> {
    #[doc(hidden)] pub stage_click: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub scrub_drag: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub toggle_play: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub step_prev: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub step_next: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub cycle_cadence: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub jump_first_suspicious: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub jump_prev_suspicious: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub jump_next_suspicious: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub toggle_trails: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub toggle_unchanged: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub cycle_overlap: &'a dyn Fn(El) -> El,
    #[doc(hidden)] pub select_element: &'a dyn Fn(El, Option<u32>) -> El,
    #[doc(hidden)] pub set_tab: &'a dyn Fn(El, InspectorTab) -> El,
    #[doc(hidden)] pub select_semantic_delta: &'a dyn Fn(El, usize) -> El,
    #[doc(hidden)] pub seek_frame: &'a dyn Fn(El, usize) -> El,
}
