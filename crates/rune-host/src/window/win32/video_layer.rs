//! Windows: a playing clip shown on its own layer under the window's UI
//! (`video::windows::layer`), so playing draws no UI frame per picture.
//!
//! The layer is a DirectComposition visual under the UI's; the UI punches the video's place out of
//! its pixels, so corners, clips, opacity and anything drawn over the video stay the UI's own. A
//! swap chain's present and a DirectComposition commit land on different compositions, so the
//! layer only shows while the video's place is still: while it moves (scrolling, a resize, a
//! fade), the UI draws the pictures, as it does without a layer. Once it has held still for a
//! frame, the decoder presents on the layer at its size; once a picture is there, the visual is
//! moved, committed and waited for, and the UI punches from that frame on.
//!
//! The UI's swap chain composites premultiplied only while a layer shows: DWM then blends every
//! region the UI presents, which costs nothing while it's still but 12-15% of an integrated GPU
//! while it animates (`proof\video-win\layer`).

use crate::native_surface::{NativeSurface, SurfaceDraw, place};
use crate::platform::win32::dcomp_handover::Handover;
use crate::time::Instant;
use crate::video::{LayerStatus, LayerSurface};
use std::sync::Arc;
use std::time::Duration;
use rune_gpu::win_com::IDCompositionVisual;

/// How long no layer shows before the UI's swap chain goes back to opaque.
#[doc(hidden)] pub const OPAQUE_AFTER: Duration = Duration::from_secs(2);

/// Who shows one clip's pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Phase {
    /// The UI draws them: the first, a paused clip's, one whose place moves, one in an isolated
    /// layer, one the decoder can't layer.
    Drawn,
    /// Its place held still for a frame: the decoder presents on the layer at `size`.
    Placing { size: (u32, u32) },
    /// The layer at `at` shows them under the UI, which punches their place out.
    Layered { size: (u32, u32), at: (i32, i32) },
}

/// What one frame saw of a clip.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct Seen {
    /// Its place is the last frame's.
    pub still: bool,
    /// It could go on a layer: playing, layerable, drawn in the window's own pass, and the
    /// window composites a layer (premultiplied, handed over, the punch compiled).
    pub ready: bool,
    /// The decoder presented a picture on the layer at the asked size.
    pub showing: bool,
    pub size: (u32, u32),
    pub at: (i32, i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Effect {
    /// The decoder presents on the layer at this size, or (None) leaves the pictures to the UI.
    Ask(Option<(u32, u32)>),
    /// Move the layer's visual to `at`, commit, and wait for DWM to take it.
    Show { at: (i32, i32) },
    /// Punch the clip's place out this frame.
    Punch,
}

#[doc(hidden)] pub fn step(phase: &mut Phase, seen: Seen) -> Effect {
    match *phase {
        Phase::Drawn if seen.still && seen.ready => {
            *phase = Phase::Placing { size: seen.size };
            Effect::Ask(Some(seen.size))
        }
        Phase::Drawn => Effect::Ask(None),
        Phase::Placing { size } if !seen.still || !seen.ready || seen.size != size => {
            *phase = Phase::Drawn;
            Effect::Ask(None)
        }
        Phase::Placing { size } if seen.showing => {
            *phase = Phase::Layered { size, at: seen.at };
            Effect::Show { at: seen.at }
        }
        Phase::Placing { size } => Effect::Ask(Some(size)),
        Phase::Layered { size, at } if seen.still && seen.ready && seen.showing && seen.size == size && seen.at == at => Effect::Punch,
        Phase::Layered { .. } => {
            *phase = Phase::Drawn;
            Effect::Ask(None)
        }
    }
}

/// The place a clip's frame was drawn at; equal two frames running means it held still.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Place {
    image: [f32; 4],
    node: [f32; 4],
    radii: [f32; 4],
    #[doc(hidden)] pub clip: [f32; 4],
    fade: [u32; 4],
    #[doc(hidden)] pub opacity: f32,
}

#[doc(hidden)] pub struct Entry {
    #[doc(hidden)] pub key: usize,
    #[doc(hidden)] pub video: Arc<crate::video::Shared>,
    #[doc(hidden)] pub phase: Phase,
    #[doc(hidden)] pub last: Option<Place>,
    /// The last frame drew it inside an isolated layer, where a punch can't reach the window.
    #[doc(hidden)] pub isolated: bool,
    /// Its layer's visual, and the id of the decoder's layer it shows (`visual_for`).
    #[doc(hidden)] pub visual: Option<(IDCompositionVisual, u64)>,
    /// What `RUNE_VIDEO_LOG` last printed about it.
    #[doc(hidden)] pub logged: Option<LogWhy>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct LogWhy {
    #[doc(hidden)] pub running: bool,
    #[doc(hidden)] pub refused: bool,
    #[doc(hidden)] pub isolated: bool,
    #[doc(hidden)] pub duplicate: bool,
    #[doc(hidden)] pub handed: bool,
    #[doc(hidden)] pub premultiplied: bool,
    #[doc(hidden)] pub punch_ready: bool,
    #[doc(hidden)] pub still: bool,
    #[doc(hidden)] pub showing: bool,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct FrameEnv {
    #[doc(hidden)] pub handed: Option<Instant>,
    #[doc(hidden)] pub premultiplied: bool,
    #[doc(hidden)] pub punch_ready: bool,
    #[doc(hidden)] pub fixed_alpha: bool,
    #[doc(hidden)] pub enabled: bool,
}

/// What a frame does about the window's layers.
#[derive(Default)]
#[doc(hidden)] pub struct Frame {
    /// The surfaces to punch out (`Renderer::set_punched_surfaces`).
    pub punched: Vec<usize>,
    /// A clip is on its way to its layer: draw again.
    pub again: bool,
}

/// The UI's swap chain going back to opaque once no clip has wanted a layer for `OPAQUE_AFTER`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Opaque {
    /// Nothing to wait for: a clip wants a layer, the swap chain is opaque already, or the switch
    /// is queued (`pending_alpha`).
    #[default]
    Idle,
    /// It switches at this instant; the window wakes for it (`opaque_deadline`), drawn or not.
    At(Instant),
    /// That instant passed with no frame: the next one runs `VideoLayers::frame`, which queues it.
    Owed,
}

#[derive(Default)]
#[doc(hidden)] pub struct VideoLayers {
    #[doc(hidden)] pub entries: Vec<Entry>,
    /// The UI's swap chain should composite premultiplied (Some(true)) or opaque (Some(false));
    /// `Host::draw` makes it so before its next frame.
    #[doc(hidden)] pub pending_alpha: Option<bool>,
    /// Since when no clip has wanted a layer.
    #[doc(hidden)] pub unused_since: Option<Instant>,
    #[doc(hidden)] pub opaque: Opaque,
    /// The swap chain stays premultiplied whether a clip wants a layer or not: its display may
    /// follow an opaque swap chain's presents with its refresh rate (`vrr_guard`), or the window
    /// itself is transparent and owns its premultiplied alpha mode.
    #[doc(hidden)] pub hold: bool,
    /// Latched when switching the swap chain to premultiplied failed, preventing retry loops.
    #[doc(hidden)] pub alpha_refused: bool,
}

impl VideoLayers {
    /// Before a frame's surfaces are prepared: steps each drawn clip and carries out its effect.
    #[doc(hidden)] pub fn frame(
        &mut self,
        draws: &[SurfaceDraw],
        instances: &[crate::render::Instance],
        handover: Option<&Handover>,
        premultiplied: bool,
        punch_ready: bool,
        fixed_alpha: bool,
    ) -> Frame {
        let Some(hooks) = crate::render::runtime_hooks::video_layer() else {
            debug_assert!(
                draws.is_empty() && self.entries.is_empty(),
                "video draws or layers present without video hook registered"
            );
            let mut out = Frame::default();
            self.finish_frame(
                false,
                premultiplied,
                fixed_alpha,
                handover.map(|_| crate::time::now()),
                &mut out,
            );
            return out;
        };
        let env = FrameEnv {
            handed: handover.map(|_| crate::time::now()),
            premultiplied,
            punch_ready,
            fixed_alpha,
            enabled: enabled(),
        };
        self.frame_with(
            draws,
            instances,
            env,
            hooks.video_layer,
            hooks.video_unlayer,
            |entry, surface, at| show(handover, entry, surface, at),
            |entry| release(handover, entry),
            || {
                if let Some(h) = handover {
                    h.commit().ok();
                }
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn frame_with(
        &mut self,
        draws: &[SurfaceDraw],
        instances: &[crate::render::Instance],
        env: FrameEnv,
        mut layer_fn: impl FnMut(&Arc<crate::video::Shared>, Option<(u32, u32)>) -> LayerStatus,
        mut unlayer_fn: impl FnMut(&Arc<crate::video::Shared>, &NativeSurface),
        mut show_fn: impl FnMut(&mut Entry, Option<LayerSurface>, (i32, i32)) -> Result<(), String>,
        mut release_fn: impl FnMut(&Entry),
        mut commit_fn: impl FnMut(),
    ) -> Frame {
        let mut out = Frame::default();
        let window_ready = env.handed.is_some() && env.premultiplied && env.punch_ready && env.enabled;
        let isolated_now = crate::render::isolated_surfaces(draws, instances);
        let mut wanted = false;
        let mut kept = Vec::with_capacity(draws.len());
        for (draw_index, d) in draws.iter().enumerate() {
            let (Some(video), Some(frame)) = (crate::video::surface_shared(&d.surface), d.surface.latest()) else { continue };
            let key = d.surface.key();
            if kept.contains(&key) {
                // Drawn more than once in one frame: already stepped as non-layerable on its first draw.
                continue;
            }
            kept.push(key);
            let duplicate = drawn_multiple_times(draws, key);
            let upright = frame.orient.upright(frame.size);
            let image = place::image_rect(d.rect, upright, d.fit, d.place);
            let here = Place { image, node: d.rect, radii: d.radii, clip: d.clip, fade: d.fade, opacity: d.opacity };
            let entry = match self.entries.iter().position(|e| e.key == key) {
                Some(i) => &mut self.entries[i],
                None => {
                    self.entries.push(Entry { key, video, phase: Phase::Drawn, last: None, isolated: false, visual: None, logged: None });
                    self.entries.last_mut().unwrap()
                }
            };
            let size = (image[2].round().max(1.0) as u32, image[3].round().max(1.0) as u32);
            let at = (image[0].round() as i32, image[1].round() as i32);
            let still = entry.last == Some(here);
            entry.last = Some(here);
            let ask = match entry.phase {
                Phase::Placing { size } | Phase::Layered { size, .. } => Some(size),
                Phase::Drawn => None,
            };
            let status = layer_fn(&entry.video, ask);
            let isolated = isolated_now[draw_index] || entry.isolated;
            let layerable = status.running
                && !status.refused
                && !isolated
                && !duplicate
                && !entry.video.has_active_grade()
                && d.opacity > 0.0
                && d.filter == crate::ImageFilter::Linear;
            wanted |= layerable && still && env.enabled;
            let seen = Seen { still, ready: layerable && window_ready, showing: status.showing, size, at };
            let before = entry.phase;
            let effect = step(&mut entry.phase, seen);
            if logging() {
                let why = LogWhy {
                    running: status.running,
                    refused: status.refused,
                    isolated,
                    duplicate,
                    handed: env.handed.is_some(),
                    premultiplied: env.premultiplied,
                    punch_ready: env.punch_ready,
                    still,
                    showing: status.showing,
                };
                if entry.phase != before || entry.logged != Some(why) {
                    entry.logged = Some(why);
                    eprintln!(
                        "rune video layer: {before:?} -> {:?} (running {}, refused {}, isolated {}, duplicate {}, handed {}, premultiplied {}, punch {}, still {}, showing {}) at {at:?} size {size:?}",
                        entry.phase,
                        why.running,
                        why.refused,
                        why.isolated,
                        why.duplicate,
                        why.handed,
                        why.premultiplied,
                        why.punch_ready,
                        why.still,
                        why.showing,
                    );
                }
            }
            match effect {
                Effect::Ask(next) => {
                    if next != ask {
                        layer_fn(&entry.video, next);
                    }
                    // Back from the layer: this frame draws the picture for now, not the one
                    // the surface held when the layer took over.
                    if matches!(before, Phase::Layered { .. }) {
                        unlayer_fn(&entry.video, &d.surface);
                    }
                    out.again |= next.is_some();
                }
                Effect::Show { at } => match show_fn(entry, status.surface, at) {
                    Ok(()) => out.punched.push(key),
                    Err(e) => {
                        let msg = format!("a clip's layer couldn't show, the window draws it: {e}");
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                            None,
                            &msg,
                        );
                        entry.phase = Phase::Drawn;
                        layer_fn(&entry.video, None);
                    }
                },
                Effect::Punch => out.punched.push(key),
            }
        }
        // Clips no longer drawn leave their layers.
        let before = self.entries.len();
        self.entries.retain(|e| {
            let drawn = kept.contains(&e.key);
            if !drawn {
                release_fn(e);
            }
            drawn
        });
        if self.entries.len() != before {
            commit_fn();
        }
        self.finish_frame(wanted, env.premultiplied, env.fixed_alpha, env.handed, &mut out);
        out
    }

    /// `handed`: the instant of a frame drawn on DirectComposition's visual.
    /// `fixed_alpha`: the window owns its swap-chain alpha mode (e.g. a transparent window), so
    /// `VideoLayers` never asks `Host::rebind_alpha` to switch it.
    #[doc(hidden)] pub fn finish_frame(&mut self, wanted: bool, premultiplied: bool, fixed_alpha: bool, handed: Option<Instant>, out: &mut Frame) {
        if fixed_alpha {
            self.pending_alpha = None;
            self.unused_since = None;
            self.opaque = Opaque::Idle;
            return;
        }
        self.follow_alpha(wanted || self.hold, premultiplied, handed);
        out.again |= self.pending_alpha.is_some();
    }

    /// Whether any entry is ready to retire its DirectComposition visual inside [`Self::drawn`].
    #[inline]
    #[doc(hidden)] pub fn has_retiring_visual(&self) -> bool {
        self.entries.iter().any(|e| e.phase == Phase::Drawn && e.visual.is_some())
    }

    /// After a frame was drawn: which clips it drew inside an isolated layer, and retiring any
    /// DirectComposition visual whose clip has returned to `Phase::Drawn` now that the
    /// non-punched UI frame has presented over it.
    #[doc(hidden)] pub fn drawn(&mut self, handover: Option<&Handover>, isolated: impl Fn(usize) -> Option<bool>) {
        let mut removed = false;
        for e in &mut self.entries {
            e.isolated = isolated(e.key).unwrap_or(false);
            if retire_drawn_visual(e.phase, &mut e.visual, |v| {
                if let Some(h) = handover {
                    h.remove(v);
                }
            }) {
                removed = true;
            }
        }
        if removed
            && let Some(h) = handover
        {
            h.commit().ok();
        }
    }

    /// The window is covered, minimised or goes: every clip's pictures go back to the UI, which
    /// draws them when it next draws, and the decoders stop presenting.
    #[doc(hidden)] pub fn release(&mut self, handover: Option<&Handover>) {
        for e in self.entries.drain(..) {
            release(handover, &e);
        }
        if let Some(h) = handover {
            h.commit().ok();
        }
        // The next frame drawn waits again, or switches, from the same `unused_since`.
        self.opaque = Opaque::Idle;
    }

    /// Whether any video clip currently requires or is actively transitioning onto a premultiplied
    /// DirectComposition layer (used by `WinUnderAlpha` to avoid downgrading alpha underneath an
    /// active video layer).
    #[doc(hidden)] pub fn wants_premultiplied(&self) -> bool {
        self.pending_alpha == Some(true)
            || self.entries.iter().any(|e| !matches!(e.phase, Phase::Drawn))
    }

    /// Keeps the swap chain premultiplied (`hold`).
    #[doc(hidden)] pub fn hold_premultiplied(&mut self, on: bool) {
        self.hold = on;
        if on {
            self.alpha_refused = false;
            self.unused_since = None;
            if self.pending_alpha == Some(false) {
                self.pending_alpha = None;
            }
            self.opaque = Opaque::Idle;
        }
    }

    /// Records a failed swap-chain alpha switch so the window does not retry every frame.
    #[doc(hidden)] pub fn alpha_failed(&mut self, premultiplied: bool) {
        if premultiplied {
            self.hold = false;
            self.alpha_refused = true;
        } else {
            self.unused_since = None;
        }
    }

    /// Whether the window must draw and run [`Self::frame`] even when the UI and surface stamps
    /// match what was last presented: a clip is still moving onto its layer, a swap-chain alpha
    /// switch is queued, or a layered clip stopped running or showing and needs `unlayer`.
    #[doc(hidden)] pub fn needs_frame(&self) -> bool {
        self.needs_frame_with(|video, size| {
            crate::render::runtime_hooks::video_layer().is_some_and(|h| (h.video_layer_showing)(video, size))
        })
    }

    #[doc(hidden)] pub fn needs_frame_with(&self, showing: impl Fn(&Arc<crate::video::Shared>, (u32, u32)) -> bool) -> bool {
        self.pending_alpha.is_some()
            || self.opaque == Opaque::Owed
            || self.entries.iter().any(|e| match e.phase {
                Phase::Drawn => false,
                Phase::Placing { .. } => true,
                Phase::Layered { size, .. } => e.isolated || e.video.has_active_grade() || !showing(&e.video, size),
            })
    }

    /// The alpha the UI's swap chain should switch to before the next frame, once.
    #[doc(hidden)] pub fn take_alpha(&mut self) -> Option<bool> {
        self.pending_alpha.take()
    }

    /// When the window wakes to put the swap chain back to opaque (`opaque_due`): a window at rest
    /// draws no frame that would.
    #[doc(hidden)] pub fn opaque_deadline(&self) -> Option<Instant> {
        match self.opaque {
            Opaque::At(at) => Some(at),
            Opaque::Idle | Opaque::Owed => None,
        }
    }

    /// At the start of a turn: whether the opaque switch came due, so the window must draw the
    /// frame that queues it (`needs_frame` holds until one runs `Self::frame`).
    #[doc(hidden)] pub fn opaque_due(&mut self, now: impl FnOnce() -> Instant) -> bool {
        match self.opaque {
            Opaque::At(at) if now() >= at => {
                self.opaque = Opaque::Owed;
                true
            }
            Opaque::At(_) | Opaque::Idle | Opaque::Owed => false,
        }
    }

    fn follow_alpha(&mut self, wanted: bool, premultiplied: bool, handed: Option<Instant>) {
        self.opaque = Opaque::Idle;
        let Some(now) = handed else { return };
        if wanted {
            self.unused_since = None;
            if !premultiplied && !self.alpha_refused {
                self.pending_alpha = Some(true);
            }
            return;
        }
        let since = *self.unused_since.get_or_insert(now);
        if !premultiplied {
            return;
        }
        if now.saturating_duration_since(since) >= OPAQUE_AFTER {
            self.pending_alpha = Some(false);
        } else {
            self.opaque = Opaque::At(since + OPAQUE_AFTER);
        }
    }
}

/// The visual that shows `surface`: the one `kept` when it was made for that layer, else a new
/// one from `make`, after `remove` takes the old one out. Which layer a visual shows is told by
/// the layer's id, never by its surface handle's value: the decoder closes a clip's layer and
/// makes a new one at every pause, seek and move, and Windows often gives the new handle the
/// closed one's value. A visual kept for that value shows the closed surface, and the pictures
/// the decoder presents on the new one never reach the screen.
#[doc(hidden)] pub fn visual_for<V>(kept: &mut Option<(V, u64)>, surface: LayerSurface, make: impl FnOnce(usize) -> Result<V, String>, remove: impl FnOnce(&V)) -> Result<&V, String> {
    if kept.as_ref().is_none_or(|(_, shown)| *shown != surface.id) {
        if let Some((old, _)) = kept.take() {
            remove(&old);
        }
        *kept = Some((make(surface.handle)?, surface.id));
    }
    kept.as_ref().map(|(visual, _)| visual).ok_or_else(|| "the layer has no visual".to_string())
}

/// Puts the clip's visual at `at`, made from the layer's surface handle the first time it shows
/// that layer, and waits for DWM to take it, so the frame that punches lands over it.
#[allow(unsafe_code)]
#[doc(hidden)] pub fn show(handover: Option<&Handover>, entry: &mut Entry, surface: Option<LayerSurface>, at: (i32, i32)) -> Result<(), String> {
    let handover = handover.ok_or("the window isn't on DirectComposition")?;
    let surface = surface.ok_or("the layer has no surface yet")?;
    let visual = visual_for(&mut entry.visual, surface, |handle| handover.add_under(handle), |old| handover.remove(old))?;
    // SAFETY: COM calls on a visual of the window's DirectComposition device.
    unsafe {
        visual.SetOffsetX2(at.0 as f32).map_err(|e| format!("SetOffsetX: {e}"))?;
        visual.SetOffsetY2(at.1 as f32).map_err(|e| format!("SetOffsetY: {e}"))?;
    }
    handover.commit_and_wait()
}

/// Whether `key` appears more than once in `draws` during the same frame.
///
/// DirectComposition hosts one visual per clip and bypasses `NativeSurface` while active
/// (`Screen::Layer`), while `SurfaceRenderer` punches every draw sharing `key`. Keeping
/// multi-draw surfaces on the UI shader path lets every draw render live with its own rect,
/// placement and sampling filter without punching transparent holes.
#[doc(hidden)] pub fn drawn_multiple_times(draws: &[SurfaceDraw], key: usize) -> bool {
    draws.iter().filter(|d| d.surface.key() == key).take(2).count() > 1
}

/// `RUNE_VIDEO_LAYER=0` keeps every clip's pictures in the UI, as without layers.
#[doc(hidden)] pub fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_VIDEO_LAYER").is_none_or(|v| v != "0"))
}

/// `RUNE_VIDEO_LOG` set: each clip's way to its layer.
fn logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_VIDEO_LOG").is_some_and(|v| v != "0"))
}

/// Takes `kept` out and passes its visual to `remove` once the clip is back in `Phase::Drawn`
/// (after the non-punched UI frame has presented), so a stale upright visual never lingers behind
/// a rotated, translucent or moved clip.
#[doc(hidden)] pub fn retire_drawn_visual<V>(phase: Phase, kept: &mut Option<(V, u64)>, remove: impl FnOnce(&V)) -> bool {
    if phase == Phase::Drawn
        && let Some((visual, _)) = kept.take()
    {
        remove(&visual);
        true
    } else {
        false
    }
}

#[doc(hidden)] pub fn release(handover: Option<&Handover>, e: &Entry) {
    if let Some(h) = crate::render::runtime_hooks::video_layer() {
        (h.video_layer)(&e.video, None);
    }
    if let (Some(h), Some((v, _))) = (handover, &e.visual) {
        h.remove(v);
    }
}
