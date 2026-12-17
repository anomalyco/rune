//! Stage time controls: playback speed presets (`1×`, `½×`, `¼×`, `⅒×`), pause (`0×`),
//! single-frame stepping while paused, and reset.

use std::cell::Cell;

use super::view::{icon_button, selected};
use super::*;

/// Available stage time-scale presets: `(button label, menu label, scale factor)`.
#[doc(hidden)] pub const TIME_SCALES: &[(&str, &str, f32)] = &[
    ("1×", "1×  Normal", 1.0),
    ("½×", "½×  0.5×", 0.5),
    ("¼×", "¼×  0.25×", 0.25),
    ("⅒×", "⅒×  0.1×", 0.1),
];

/// One stepped frame while the stage is paused (60 Hz animation step, in seconds).
#[doc(hidden)] pub const STEP_FRAME: f64 = 1.0 / 60.0;

/// Stage-level animation clock override, multiplied with the open story's own `Cx::time_scale`.
#[doc(hidden)] pub struct StageTime {
    /// Index into [`TIME_SCALES`] (`0` = `1×`).
    scale: usize,
    /// Whether the stage clock is paused (`0×`).
    paused: bool,
    /// Single-frame steps queued while paused, drained by `step_motion`.
    pending_steps: u32,
    /// The open story's own `Cx::time_scale` (reset to `app_time_scale` on each stage swap so
    /// stage scaling never compounds across repeated view commits).
    story_scale: Cell<f32>,
}

impl Default for StageTime {
    fn default() -> Self {
        Self { scale: 0, paused: false, pending_steps: 0, story_scale: Cell::new(1.0) }
    }
}

impl StageTime {
    #[doc(hidden)] pub fn label(&self) -> &'static str {
        TIME_SCALES[self.scale].0
    }

    #[doc(hidden)] pub fn stage_scale(&self) -> f32 {
        TIME_SCALES[self.scale].2
    }

    #[doc(hidden)] pub fn is_paused(&self) -> bool {
        self.paused
    }

    #[doc(hidden)] pub fn is_default(&self) -> bool {
        self.scale == 0 && !self.paused
    }

    #[doc(hidden)] pub fn set_scale(&mut self, index: usize) {
        if index < TIME_SCALES.len() {
            self.scale = index;
        }
    }

    #[doc(hidden)] pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if !paused {
            self.pending_steps = 0;
        }
    }

    #[doc(hidden)] pub fn step(&mut self) {
        if self.paused {
            self.pending_steps = self.pending_steps.saturating_add(1);
        }
    }

    #[doc(hidden)] pub fn clear_steps(&mut self) {
        self.pending_steps = 0;
    }

    #[doc(hidden)] pub fn reset(&mut self) {
        self.scale = 0;
        self.paused = false;
        self.pending_steps = 0;
    }

    #[doc(hidden)] pub fn story_scale(&self) -> f32 {
        self.story_scale.get()
    }

    #[doc(hidden)] pub fn set_story_scale(&self, scale: f32) {
        if scale.is_finite() {
            self.story_scale.set(scale.clamp(0.0, 8.0));
        }
    }

    #[doc(hidden)] pub fn reset_story(&mut self, app_scale: f32) {
        self.set_story_scale(app_scale);
        self.pending_steps = 0;
    }

    #[doc(hidden)] pub fn unpaused_scale(&self) -> f32 {
        (self.story_scale.get() * self.stage_scale()).clamp(0.0, 8.0)
    }

    #[doc(hidden)] pub fn composed_scale(&self) -> f32 {
        if self.paused { 0.0 } else { self.unpaused_scale() }
    }

    /// Drains queued single-frame steps into an animation-time delta when the playground is open
    /// and paused; returns `0.0` otherwise.
    #[doc(hidden)] pub fn take_step(&mut self, open: bool) -> f64 {
        if !open || !self.paused || self.pending_steps == 0 {
            self.pending_steps = 0;
            return 0.0;
        }
        let steps = std::mem::take(&mut self.pending_steps);
        f64::from(steps) * STEP_FRAME * f64::from(self.unpaused_scale())
    }
}

impl LiveCore {
    /// Pause/resume, optional single-frame step (shown while paused), and speed picker along the
    /// sidebar foot beside Reduce Motion and appearance.
    #[doc(hidden)] pub fn time_controls(&self, t: Theme, window_dark: bool) -> impl IntoIterator<Item = El> {
        let paused = self.time.is_paused();
        let (glyph, label) = if paused { (&PLAY, "Resume animations") } else { (&PAUSE, "Pause animations") };
        let pause = icon_button(t, "playground-time-pause", glyph, label, paused, window_dark, Request::Paused(!paused));
        let step = paused.then(|| {
            icon_button(t, "playground-time-step", &STEP_FORWARD, "Step one frame (.)", false, window_dark, Request::StepFrame)
        });
        let speed = self.time_scale_menu(t, window_dark);
        [Some(pause), step, Some(speed)].into_iter().flatten()
    }

    /// The stage's animation speed: `1×`, `½×`, `¼×`, or `⅒×` from a pop-up menu (or cycling on
    /// press where there is no native menu). Includes a reset item when slowed or paused.
    fn time_scale_menu(&self, t: Theme, window_dark: bool) -> El {
        let scale = self.time.scale;
        let slowed = scale != 0;
        let is_default = self.time.is_default();
        let current = self.time.label();
        let options: Vec<(String, String)> = TIME_SCALES
            .iter()
            .enumerate()
            .map(|(i, (_, title, _))| (i.to_string(), (*title).to_owned()))
            .collect();
        row().key("playground-time-scale").min_w(CONTROL).h(CONTROL).px(5.0).center().radius(radius::SM)
            .fill(if slowed { selected(t, window_dark) } else { Color::TRANSPARENT })
            .hover(if slowed { selected(t, window_dark) } else { t.hover }).press(t.press)
            .child(text(current).key("playground-time-scale-label").font(type_::LABEL).color(if slowed { t.text } else { t.text_secondary }))
            .role("button").label("Animation speed").help(format!("Animation speed ({current})"))
            .on_press(move |_: &mut Controls, tx: &mut Tx| {
                if !rune_runtime::runtime::host_hooks::popup_menu_supported() {
                    tx.cold_mut().playground.push(Request::TimeScale((scale + 1) % TIME_SCALES.len()));
                    return;
                }
                let mut menu = rune_el::popup_menu::PopupMenu::picker(options.clone(), &scale.to_string());
                if !is_default {
                    menu = menu.separator().item(rune_el::popup_menu::PopupItem::new("reset", "Reset to 1×"));
                }
                tx.popup_menu(menu, "playground-time-scale", |_: &mut Controls, picked, tx| {
                    let Some(id) = picked else { return };
                    if id == "reset" {
                        tx.cold_mut().playground.push(Request::ResetTime);
                    } else if let Ok(i) = id.parse() {
                        tx.cold_mut().playground.push(Request::TimeScale(i));
                    }
                });
            })
    }
}

static PAUSE: Icon = Icon {
    name: "playground-pause",
    view: 16.0,
    body: r#"<path d="M5.75 3.75V12.25M10.25 3.75V12.25" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linecap="round"/>"#,
};

static PLAY: Icon = Icon {
    name: "playground-play",
    view: 16.0,
    body: r#"<path d="M5.25 3.75L12 8L5.25 12.25Z" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linejoin="round"/>"#,
};

static STEP_FORWARD: Icon = Icon {
    name: "playground-step-forward",
    view: 16.0,
    body: r#"<path d="M4 4L9.25 8L4 12Z" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linejoin="round"/><path d="M12 4V12" stroke="currentColor" stroke-width="1.5" fill="none" stroke-linecap="round"/>"#,
};
