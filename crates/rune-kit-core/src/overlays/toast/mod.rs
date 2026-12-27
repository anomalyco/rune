//! Toast and ToastRegion (`@opencode/ui` feedback/toast).

pub mod stack;

use rune::{Color, Easing, Edge, El, Icon, LiveRegion, LoopSpec, TextStyle, Transition, Tx, col, el, icon, row, text};

use crate::{Acts, Button, ButtonVariant, ControlSize, Kit};

const DEFAULT_WIDTH: f32 = 320.0;
const DEFAULT_INSET_RIGHT: f32 = 32.0;
const DEFAULT_INSET_BOTTOM: f32 = 48.0;
const DEFAULT_ROLE: &str = "status";
const DEFAULT_PROGRESS_HEIGHT: f32 = 3.0;
const SURFACE_RADIUS: f32 = 8.0;

#[inline]
fn clamp_unit_f32(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
}

type ToastHook = Box<dyn FnOnce(crate::headless::Toast) -> crate::headless::Toast>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum ToastProgress {
    /// Static progress fraction set by [`Toast::progress`].
    Static(f32),
    /// Paused or expired countdown bar held at a fixed fraction (`0.0..=1.0`).
    Paused(f32),
    /// Running countdown bar driven linearly on the render clock from `fraction` down to `0.0`
    /// over `period` seconds (after optional `delay` when `remaining > total_secs`), keyed by
    /// `due_bits` so a new deadline restarts the bar while unrelated view rebuilds keep it going.
    Countdown {
        fraction: f32,
        period: f64,
        delay: f64,
        due_bits: u64,
    },
}

pub struct Toast {
    title: Option<String>,
    description: Option<String>,
    wrap_title: bool,
    icon: Option<El>,
    children: Vec<El>,
    actions: Vec<El>,
    close: Option<Acts>,
    progress: Option<ToastProgress>,
    progress_color: Option<Color>,
    progress_height: f32,
    width: f32,
    role: &'static str,
    live: Option<LiveRegion>,
    hover: Option<ToastHook>,
    focus_within: Option<ToastHook>,
    key: String,
}

impl Toast {
    #[inline]
    pub fn new(key: impl Into<String>, title: impl Into<String>) -> Toast {
        Toast::new_inner(key.into(), Some(title.into()))
    }
    /// Creates a toast with a caller-supplied `body` element and no forced title row, preserving
    /// the standard toast surface, elevation, live-region role, hover/focus hooks, optional
    /// progress or countdown bar, optional action row, and enter motion.
    ///
    /// When [`Self::icon`], [`Self::lead`], [`Self::on_close`], or [`Self::closable`] is also set
    /// without [`Self::description`], `body` is placed inside the top row beside those accessories
    /// instead of beneath an empty header.
    #[inline]
    pub fn custom(key: impl Into<String>, body: El) -> Toast {
        Toast::custom_inner(key.into(), body)
    }
    fn custom_inner(key: String, body: El) -> Toast {
        let mut toast = Toast::new_inner(key, None);
        toast.children.push(body);
        toast
    }
    fn new_inner(key: String, title: Option<String>) -> Toast {
        Toast {
            key,
            title,
            description: None,
            wrap_title: false,
            icon: None,
            children: Vec::new(),
            actions: Vec::new(),
            close: None,
            progress: None,
            progress_color: None,
            progress_height: DEFAULT_PROGRESS_HEIGHT,
            width: DEFAULT_WIDTH,
            role: DEFAULT_ROLE,
            live: None,
            hover: None,
            focus_within: None,
        }
    }
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }
    /// Wraps the title across lines instead of truncating it to one line (`false` by default).
    pub fn wrap_title(mut self, wrap: bool) -> Self {
        self.wrap_title = wrap;
        self
    }
    /// A 16 point icon in the theme's base icon colour.
    pub fn icon(mut self, k: &Kit, i: &'static Icon) -> Self {
        self.icon = Some(icon(i, k.text_size(16.0)).color(k.c.icon_base));
        self
    }
    /// Any 16 point leading element (coloured icons, a loader).
    pub fn lead(mut self, e: El) -> Self {
        self.icon = Some(e);
        self
    }
    /// Appends custom body content (a progress bar, error details, a countdown bar) between the
    /// header row and any action buttons. Custom children stay outside the header's hidden
    /// accessibility summary so interactive and live controls remain reachable.
    pub fn child(mut self, child: El) -> Self {
        self.children.push(child);
        self
    }
    /// Fixes the toast width in points (default `320.0`). Non-finite values are ignored and
    /// negative values clamp to `0.0`.
    pub fn width(mut self, width: f32) -> Self {
        if width.is_finite() {
            self.width = width.max(0.0);
        }
        self
    }
    /// Accessible role for the toast (`"status"` by default, announcing politely). Pass `"alert"`
    /// for error or failure toasts so assistive technology announces them assertively. Blank
    /// values are ignored.
    ///
    /// ```
    /// # use rune_kit_core::{Kit, Toast};
    /// # let kit = Kit::neutral(true);
    /// let _toast = Toast::new("err", "Save failed").role("alert").build(&kit);
    /// ```
    pub fn role(mut self, role: &'static str) -> Self {
        if !role.trim().is_empty() {
            self.role = role;
        }
        self
    }
    /// Overrides the toast's live-region politeness ([`El::live_region`](rune::El::live_region)).
    /// When unset, politeness follows [`Self::role`] (`Polite` for `"status"`, `Assertive` for
    /// `"alert"`).
    pub fn live_region(mut self, live: LiveRegion) -> Self {
        self.live = Some(live);
        self
    }
    /// Called with `true` when the pointer enters the toast (descendants included) and `false`
    /// when it leaves ([`El::on_hover_change`](rune::El::on_hover_change)), for pausing
    /// auto-dismiss timers on hover.
    pub fn on_hover_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.hover = Some(Box::new(move |t| t.on_hover_change(f)));
        self
    }
    /// State-independent variant of [`Self::on_hover_change`]
    /// ([`El::on_hover_change_any`](rune::El::on_hover_change_any)).
    pub fn on_hover_change_any(mut self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.hover = Some(Box::new(move |t| t.on_hover_change_any(f)));
        self
    }
    /// Called with `true` when focus enters any focusable descendant of the toast and `false` when
    /// focus leaves the toast subtree
    /// ([`El::on_focus_within_change`](rune::El::on_focus_within_change)), for pausing
    /// auto-dismiss timers while keyboard focus is inside.
    pub fn on_focus_within_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.focus_within = Some(Box::new(move |t| t.on_focus_within_change(f)));
        self
    }
    /// State-independent variant of [`Self::on_focus_within_change`]
    /// ([`El::on_focus_within_change_any`](rune::El::on_focus_within_change_any)).
    pub fn on_focus_within_change_any(mut self, f: impl Fn(bool, &mut Tx) + 'static) -> Self {
        self.focus_within = Some(Box::new(move |t| t.on_focus_within_change_any(f)));
        self
    }
    /// A primary (neutral) or secondary (ghost) small action button.
    pub fn action<S: 'static>(
        mut self,
        k: &Kit,
        label: &str,
        primary: bool,
        f: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        let v = if primary { ButtonVariant::Neutral } else { ButtonVariant::Ghost };
        self.actions.push(Button::new(label).variant(v).control_size(ControlSize::Regular).on_press(f).build(k));
        self
    }
    /// Shows the close button; `f` dismisses.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        let mut a = Acts::default();
        a.press(f);
        self.close = Some(a);
        self
    }
    /// Shows the close button without a handler (galleries).
    pub fn closable(mut self) -> Self {
        self.close.get_or_insert_with(Acts::default);
        self
    }
    /// Displays a decorative bottom-edge progress / countdown bar filled to `fraction`, clamped
    /// to `0.0..=1.0` (`NaN` maps to `0.0`). Off by default.
    pub fn progress(mut self, fraction: f32) -> Self {
        self.progress = Some(ToastProgress::Static(clamp_unit_f32(fraction)));
        self
    }
    /// Overrides the fill colour of the bottom-edge progress / countdown bar (`k.c.border_active`
    /// by default).
    pub fn progress_color(mut self, color: Color) -> Self {
        self.progress_color = Some(color);
        self
    }
    /// Overrides the thickness in points of the bottom-edge progress / countdown bar (`3.0` pt by
    /// default). Non-finite values are ignored and negative values clamp to `0.0`.
    pub fn progress_height(mut self, height: f32) -> Self {
        if height.is_finite() {
            self.progress_height = height.max(0.0);
        }
        self
    }
    /// Computes the remaining countdown fraction (`0.0..=1.0`) for a [`stack::ToastTimer`] given
    /// its total auto-dismiss duration `total_secs` and current app clock `now` ([`Tx::clock`]).
    ///
    /// Returns `None` for [`stack::ToastTimer::Forever`] so persistent toasts omit the countdown
    /// bar. While paused ([`stack::ToastTimer::Paused`]), the returned fraction stays frozen at
    /// `left / total_secs` regardless of `now`. Non-finite or non-positive durations clamp to
    /// `Some(0.0)`.
    pub fn countdown_fraction(timer: stack::ToastTimer, total_secs: f64, now: f64) -> Option<f32> {
        let ratio = |rem: f64| -> f32 {
            if !total_secs.is_finite() || total_secs <= 0.0 || !rem.is_finite() {
                return 0.0;
            }
            (rem / total_secs).clamp(0.0, 1.0) as f32
        };
        match timer {
            stack::ToastTimer::Forever => None,
            stack::ToastTimer::Running { due } => {
                if !now.is_finite() || !due.is_finite() {
                    Some(0.0)
                } else {
                    Some(ratio(due - now))
                }
            }
            stack::ToastTimer::Paused { left } => Some(ratio(left)),
        }
    }
    /// Displays an auto-dismiss countdown bar driven by a [`stack::ToastTimer`] (from
    /// [`stack::ToastStack`]), its total duration `total_secs`, and the app clock `now`.
    ///
    /// While running ([`stack::ToastTimer::Running`]), the fill animates linearly on the render
    /// clock from its starting fraction to `0.0` over the remaining time with zero `view()`
    /// rebuilds; callers only need to rebuild on state changes (shown, paused, resumed, dismissed).
    /// [`stack::ToastTimer::Paused`] holds the bar still at its remaining fraction, and
    /// [`stack::ToastTimer::Forever`] clears the indicator.
    pub fn countdown(mut self, timer: stack::ToastTimer, total_secs: f64, now: f64) -> Self {
        let Some(fraction) = Self::countdown_fraction(timer, total_secs, now) else {
            self.progress = None;
            return self;
        };
        self.progress = Some(match timer {
            stack::ToastTimer::Running { due } if fraction > 0.0 => {
                let remaining = due - now;
                let period = remaining.min(total_secs);
                let delay = (remaining - total_secs).max(0.0);
                if remaining.is_finite()
                    && period.is_finite()
                    && period > 0.0
                    && delay.is_finite()
                    && delay >= 0.0
                {
                    let due_bits = if due == 0.0 { 0.0_f64.to_bits() } else { due.to_bits() };
                    ToastProgress::Countdown { fraction, period, delay, due_bits }
                } else {
                    ToastProgress::Paused(0.0)
                }
            }
            _ => ToastProgress::Paused(fraction),
        });
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let has_icon = self.icon.is_some();
        let has_title = self.title.is_some();
        let described = self.description.clone().unwrap_or_default();
        let mut children = self.children;
        let has_header = has_title || self.description.is_some() || has_icon || self.close.is_some();
        let mut surface = k.elevate(
            col().w(self.width).padding(12.0).gap(12.0).radius(SURFACE_RADIUS).fill(c.layer_01),
            &k.elevation.floating,
        );
        if has_header {
            let mut top = row().key("top").w_full().gap(12.0).items_start();
            if let Some(i) = self.icon {
                top = top.child(
                    el().key("icon").size(k.text_size(16.0), k.text_size(20.0)).center().child(i).a11y_hidden(),
                );
            }
            if has_title || self.description.is_some() {
                // The status's name and description read the title and the line under it.
                let mut content = col().key("content").grow(1.0).shrink().gap(4.0).a11y_hidden();
                if let Some(ref title_text) = self.title {
                    let title = text(title_text.clone())
                        .key("title")
                        .font(TextStyle { line_height: k.text_size(20.0), ..k.ty.ui_medium })
                        .color(c.text_base);
                    let title = if self.wrap_title { title.wrap().w_full() } else { title.truncate() };
                    content = content.child(title);
                }
                if let Some(d) = self.description {
                    content = content.child(
                        text(d).key("description").font(k.ty.ui).color(c.text_muted).wrap().w_full(),
                    );
                }
                top = top.child(content);
            } else if !children.is_empty() {
                let body = children.remove(0);
                top = top.child(col().grow(1.0).shrink().child(body));
            }
            if let Some(a) = self.close {
                let visual_side = k.text_size(20.0);
                let b = if k.touch_controls() {
                    let hit_side = k.touch_floor(visual_side);
                    let pad = ((hit_side - visual_side) * 0.5).max(0.0);
                    let visual = k.apply_interaction_motion(
                        row()
                            .key("close-visual")
                            .size(visual_side, visual_side)
                            .center()
                            .radius(4.0)
                            .group_fill(c.hover)
                            .a11y_hidden()
                            .child(icon(k.glyph.close, k.text_size(16.0)).color(c.icon_muted)),
                    );
                    k.focus_ring(
                        row()
                            .key("close")
                            .role("button")
                            .label(rune::labels::label(rune::Label::Close))
                            .size(hit_side, hit_side)
                            .mx(-pad)
                            .my(-pad)
                            .center()
                            .radius(4.0)
                            .focusable(true)
                            .hover_group_pointer()
                            .child(visual),
                        2.0,
                        0.0,
                    )
                } else {
                    k.interactive(k.focus_ring(
                        row()
                            .key("close")
                            .role("button")
                            .label(rune::labels::label(rune::Label::Close))
                            .size(visual_side, visual_side)
                            .hit_slop(((24.0 - visual_side) * 0.5).max(0.0))
                            .center()
                            .radius(4.0)
                            .focusable(true)
                            .child(icon(k.glyph.close, k.text_size(16.0)).color(c.icon_muted)),
                        2.0,
                        0.0,
                    ))
                };
                top = top.child(a.apply(b, true));
            }
            surface = surface.child(top);
        }
        if !children.is_empty() {
            surface = surface.children(children);
        }
        if !self.actions.is_empty() {
            let mut actions = row().key("actions").gap(8.0).flex_wrap().children(self.actions);
            if has_icon {
                actions = actions.pl(16.0 + 12.0);
            }
            surface = surface.child(actions);
        }
        if let Some(progress) = self.progress {
            let fill_color = self.progress_color.unwrap_or(c.border_active);
            let mut track = row()
                .key("progress")
                .pin(Some(0.0), None, Some(0.0), Some(0.0))
                .h(self.progress_height)
                .fill(c.surface_base)
                .clip_soft(0.0)
                .a11y_hidden();
            let fill_child = match progress {
                ToastProgress::Static(fraction) => el()
                    .key("progress-fill")
                    .h_full()
                    .w_frac(fraction)
                    .fill(fill_color)
                    .a11y_hidden(),
                ToastProgress::Paused(fraction) => {
                    track = track.instant_changes();
                    row()
                        .key("progress-paused")
                        .w_full()
                        .h_full()
                        .transition(Transition::none())
                        .a11y_hidden()
                        .child(
                            el().key("progress-fill")
                                .h_full()
                                .w_frac(fraction)
                                .fill(fill_color)
                                .transition(Transition::none())
                                .a11y_hidden(),
                        )
                }
                ToastProgress::Countdown { fraction, period, delay, due_bits } => {
                    track = track.instant_changes();
                    let spec = LoopSpec {
                        delay,
                        ..LoopSpec::slide(period, [0.0, 0.0], [-1.0, 0.0])
                            .easing(Easing::LINEAR)
                            .fps(rune_motion::AnimRate::DEFAULT_ICON_FPS)
                            .follow_clock(true)
                    };
                    row()
                        .key(format!("progress-run-{due_bits:016x}"))
                        .w_full()
                        .h_full()
                        .transition(Transition::none())
                        .a11y_hidden()
                        .child(
                            el().key("progress-fill")
                                .h_full()
                                .w_frac(fraction)
                                .fill(fill_color)
                                .mirror_in_rtl()
                                .transition(Transition::none())
                                .looping(spec)
                                .loop_times(1)
                                .a11y_hidden(),
                        )
                }
            };
            track = track.child(fill_child);
            let clip = el()
                .key("progress-clip")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .clip_rounded(SURFACE_RADIUS)
                .a11y_hidden()
                .child(track);
            surface = surface.child(clip);
        }
        let mut toast = crate::headless::Toast::new(self.key).role(self.role).content(surface);
        if let Some(title) = self.title {
            toast = toast.label(title);
        }
        if has_title || !described.is_empty() {
            toast = toast.description(described);
        }
        if let Some(live) = self.live {
            toast = toast.live_region(live);
        }
        if let Some(hover) = self.hover {
            toast = hover(toast);
        }
        if let Some(focus_within) = self.focus_within {
            toast = focus_within(toast);
        }
        toast.build().transition(Transition::move_edge(Edge::Bottom)).motion(rune::Spring::new(0.28, 0.0))
    }
}

/// The stack toasts live in (pinned 32 points from the right and 48 from the bottom, 12 points
/// apart by default; override with [`Self::pin`] and [`Self::gap`]). Mount it with `crate::root`
/// as an overlay.
pub struct ToastRegion {
    toasts: Vec<El>,
    pin: [Option<f32>; 4],
    gap: f32,
}

impl ToastRegion {
    pub fn new() -> ToastRegion {
        ToastRegion {
            toasts: Vec::new(),
            pin: [None, None, Some(DEFAULT_INSET_RIGHT), Some(DEFAULT_INSET_BOTTOM)],
            gap: stack::GAP,
        }
    }
    pub fn toast(mut self, t: El) -> Self {
        self.toasts.push(t);
        self
    }
    /// Pins the region to the given edges of the root container, matching
    /// [`El::pin`](rune::El::pin) (default `(None, None, Some(32.0), Some(48.0))`). Non-finite
    /// edge values are treated as `None`.
    pub fn pin(mut self, left: Option<f32>, top: Option<f32>, right: Option<f32>, bottom: Option<f32>) -> Self {
        let finite = |v: Option<f32>| v.filter(|x| x.is_finite());
        self.pin = [finite(left), finite(top), finite(right), finite(bottom)];
        self
    }
    /// Spacing in points between stacked toasts (default `12.0`). Non-finite values are ignored
    /// and negative values clamp to `0.0`.
    pub fn gap(mut self, gap: f32) -> Self {
        if gap.is_finite() {
            self.gap = gap.max(0.0);
        }
        self
    }
    pub fn build(self, _k: &Kit) -> El {
        let [left, top, right, bottom] = self.pin;
        crate::headless::ToastRegion::new()
            .pin(left, top, right, bottom)
            .gap(self.gap)
            .toasts(self.toasts)
            .build()
    }
}

impl Default for ToastRegion {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

