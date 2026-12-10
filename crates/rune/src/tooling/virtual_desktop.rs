//! `--desktop BACKDROP.png`: a headless run of every window an app makes, each drawn at its
//! placed frame with rounded corners and a soft shadow over a backdrop, as a screen recording of
//! the app would show them. Each window renders into its own texture with its own state; one
//! pass composites them in z-order.

use std::sync::Arc;

use serde_json::json;

use crate::AnyWindowSpec;
use crate::desktop::displays::VirtualDesktop;
use crate::render::{Gpu, OFFSCREEN_FORMAT_LINEAR, Renderer};
use crate::tooling::headless_run::WindowFrame;
use crate::tooling::{Args, Ev, Kind, Pos, Shot, StartError, Timeline, Trace};

mod composite;
pub(crate) mod displays;
#[cfg(test)] mod fit_anchor_tests;
#[cfg(test)] mod frame_spring_tests;
#[cfg(not(target_arch = "wasm32"))] mod overlay;
mod shared;
#[cfg(test)] mod tests;
mod window;

use composite::{Composite, DOWN, KEY_SHADOW, SHADOW, Slot, Target, Uniform, pixels};
#[cfg(not(target_arch = "wasm32"))] pub(crate) use overlay::DesktopOverlay;
pub(crate) use window::{Changes, Member, Window};

/// Bound on rounds of windows asking things of each other within one frame.
const PASSES: usize = 8;

/// The windows, back to front, and which has the keyboard.
struct Desk {
    members: Vec<Box<dyn Member>>,
    /// Frame index on which each dynamically opened window was added (`None` for initial windows).
    opened_on_frame: Vec<Option<usize>>,
    /// Indices into `members`, bottom first.
    z: Vec<usize>,
    focus: Focus,
    pointer: Pointer,
    files: Files,
    /// Output origin in global points, and points to pixels.
    origin: (f32, f32),
    scale: f32,
    script_prefs: crate::tooling::LivePrefs,
}

/// Which window has the keyboard. Only the key window of a frontmost app has focus, and the
/// key window is kept while the app is behind, so the window it comes back with still knows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Focus {
    /// No window is key; `active` says the app is still frontmost, so the next window to take
    /// the keyboard knows whether it has focus.
    None { active: bool },
    Key { i: usize, active: bool },
}

impl Focus {
    fn of(key: Option<usize>, active: bool) -> Self {
        key.map_or(Focus::None { active }, |i| Focus::Key { i, active })
    }

    /// The window the app makes key again when it comes back, and which a pop-up menu, a file
    /// dialog and a shortcut try first.
    fn key(self) -> Option<usize> {
        match self { Focus::None { .. } => None, Focus::Key { i, .. } => Some(i) }
    }

    /// The window that has the keyboard now: the key window while the app is frontmost.
    fn focused(self) -> Option<usize> {
        match self { Focus::Key { i, active: true } => Some(i), _ => None }
    }

    fn active(self) -> bool {
        match self { Focus::None { active } | Focus::Key { active, .. } => active }
    }
}

/// The window a script's file drag is over.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Files { None, Over(usize) }

impl Files {
    fn of(window: Option<usize>) -> Self { window.map_or(Files::None, Files::Over) }
    fn window(self) -> Option<usize> {
        match self { Files::None => None, Files::Over(i) => Some(i) }
    }
}

/// Which window the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Pointer {
    /// Over the backdrop, or no window yet.
    Out,
    Over(usize),
    /// A press on the window captured the pointer: moves and the release go to it, wherever
    /// the pointer is, until the release.
    Pressed(usize),
}

impl Pointer {
    fn window(self) -> Option<usize> {
        match self { Pointer::Out => None, Pointer::Over(i) | Pointer::Pressed(i) => Some(i) }
    }
}

impl Desk {
    fn focus(&mut self, key: Option<usize>, active: bool) {
        let next = Focus::of(key, active);
        let before = self.focus.focused();
        let after = next.focused();
        if before != after {
            if let Some(i) = before {
                if self.pointer == Pointer::Pressed(i) { self.pointer = Pointer::Over(i); }
                self.members[i].focus(false);
            }
            if let Some(i) = after { self.members[i].focus(true); }
        }
        self.focus = next;
    }

    /// The app comes back to the front or goes behind another app: the same window stays key.
    fn set_active(&mut self, active: bool) { self.focus(self.focus.key(), active); }

    /// Brings `i` to the front of its level; always-on-top windows stay above the rest.
    fn front(&mut self, i: usize) {
        self.z.retain(|&j| j != i);
        self.z.push(i);
        let members = &self.members;
        self.z.sort_by_key(|&j| members[j].z_rank());
    }

    /// The window that gets the keyboard when no window asks for it: the topmost visible one
    /// that takes clicks.
    fn topmost_visible(&self) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| self.can_key(i))
    }

    /// Whether window `i` can have the keyboard: it shows and takes clicks.
    fn can_key(&self, i: usize) -> bool {
        self.members[i].can_key()
    }

    fn apply(&mut self, i: usize, changes: Changes) {
        if changes.front && self.members[i].visible() { self.front(i); }
        if changes.keys && self.can_key(i) { self.focus(Some(i), true); }
        if changes.release_keys && self.focus.key() == Some(i) { self.focus(None, self.focus.active()); }
    }

    /// A hidden window lets go of the pointer, and a hidden key window hands the keyboard to
    /// the topmost visible one.
    fn settle_key(&mut self) {
        if self.pointer.window().is_some_and(|i| !self.members[i].visible()) { self.pointer = Pointer::Out; }
        if self.focus.key().is_some_and(|k| self.can_key(k)) { return; }
        let next = self.topmost_visible();
        if next != self.focus.key() { self.focus(next, self.focus.active()); }
    }

    /// Hosts any windows queued through `rune::open_window`, rejecting empty or already-open
    /// keys just like windowed mode. Updates `selected` when a newly opened window matches
    /// `--window KEY`.
    fn has_pending_opens(&self) -> bool {
        crate::windows::has_opened()
            || self.members.iter().any(|m| !m.finished() && (m.has_pending_shared_windows() || m.has_pending_overlays()))
    }

    fn drain_opened(
        &mut self,
        args: &Args,
        desktop: &VirtualDesktop,
        selected: &mut Option<usize>,
        opened_on_frame: Option<usize>,
        startup: bool,
    ) -> Result<(), StartError> {
        while self.has_pending_opens() {
            let mut raw = crate::windows::take_opened();
            for m in &mut self.members {
                if !m.finished() && m.has_pending_shared_windows() { raw.extend(m.take_pending_shared_windows()); }
                if !m.finished() && m.has_pending_overlays() { raw.extend(m.take_pending_overlays()); }
            }
            let specs = crate::windows::flatten_with_overlays(raw);
            if specs.is_empty() { break; }
            for spec in specs {
                if spec.key().is_empty() {
                    eprintln!("rune: empty window key");
                    spec.reject("empty window key".into());
                    continue;
                }
                if self.members.iter().any(|m| !m.finished() && m.key() == spec.key()) {
                    let reason = format!("a window keyed {:?} is already open", spec.key());
                    eprintln!("rune: {reason}");
                    spec.reject(reason);
                    continue;
                }
                let is_target = args.window.as_deref() == Some(spec.key());
                let mut member = spec.desktop(args, false, self.scale)?;
                member.apply_prefs(self.script_prefs);
                if is_target && args.tree.is_some() { member.enable_key_warnings(); }
                member.start(desktop);
                let idx = self.members.len();
                let visible = member.visible();
                self.members.push(member);
                self.opened_on_frame.push(opened_on_frame);
                self.z.push(idx);
                let members = &self.members;
                self.z.sort_by_key(|&j| members[j].z_rank());
                if is_target { *selected = Some(idx); }
                if visible {
                    self.front(idx);
                    if self.can_key(idx) { self.focus(Some(idx), true); }
                }
                if !startup {
                    self.members[idx].advance(0.0);
                }
            }
        }
        Ok(())
    }

    /// Runs `on_ready` for each member whose first frame just completed (`k == 1` for initial
    /// windows, `k == opened + 1` for dynamically opened windows), returning `true` if any ran.
    fn run_ready_for_frame(&mut self, k: usize) -> bool {
        let mut ran = false;
        for i in 0..self.members.len() {
            if self.opened_on_frame[i].map_or(k == 1, |opened| k == opened + 1) {
                ran |= self.members[i].run_on_ready();
            }
        }
        ran
    }

    /// Applies what every window asked, again while draining one window makes requests of
    /// another (a focus change runs `on_focus`, which may close its window or update others).
    fn drain(&mut self, args: &Args, desktop: &VirtualDesktop, t: f64, opened_on_frame: Option<usize>, selected: &mut Option<usize>) -> Result<(), StartError> {
        for _ in 0..PASSES {
            self.drain_opened(args, desktop, selected, opened_on_frame, false)?;
            let mut i = 0;
            while i < self.members.len() {
                let changes = self.members[i].drain(desktop, t);
                self.apply(i, changes);
                i += 1;
            }
            self.settle_key();
            if !self.has_pending_opens() && !self.members.iter().any(|m| m.pending()) { return Ok(()); }
        }
        eprintln!("rune: windows still made requests of each other after {PASSES} passes at t = {t:.3}; the rest wait a frame");
        Ok(())
    }

    /// Steps, without time passing, each shown window whose frame no longer shows what this
    /// frame's handlers asked of it, so the frame draws their result rather than a frame later.
    fn catch_up(&mut self, args: &Args, desktop: &VirtualDesktop, t: f64, opened_on_frame: Option<usize>, selected: &mut Option<usize>) -> Result<(), StartError> {
        for _ in 0..PASSES {
            let mut stepped = false;
            for m in &mut self.members {
                if m.visible() && m.stale() { m.advance(0.0); stepped = true; }
            }
            if !stepped { return Ok(()); }
            self.drain(args, desktop, t, opened_on_frame, selected)?;
        }
        Ok(())
    }

    /// Top-left in output pixels, rounded so window pixels land on output pixels.
    fn origin_px(&self, i: usize) -> (f32, f32) {
        let f = self.members[i].frame();
        (((f[0] - self.origin.0) * self.scale).round(), ((f[1] - self.origin.1) * self.scale).round())
    }

    fn origin_pt(&self, i: usize) -> (f32, f32) {
        let (x, y) = self.origin_px(i);
        (x / self.scale, y / self.scale)
    }

    fn hit(&self, (x, y): (f32, f32)) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| {
            let m = &self.members[i];
            let (ox, oy) = self.origin_pt(i);
            let f = m.frame();
            m.visible() && m.opacity() > 0.0 && x >= ox && y >= oy && x < ox + f[2] && y < oy + f[3] && m.hit_local((x - ox, y - oy))
        })
    }

    /// The element's centre in output points: the key window first, then front to back.
    fn find(&self, key: &str) -> Option<(f32, f32)> {
        let order = self.focus.key().into_iter().chain(self.z.iter().rev().copied().filter(|&i| Some(i) != self.focus.key()));
        order.filter(|&i| self.members[i].visible()).find_map(|i| {
            let (x, y) = self.members[i].find(key)?;
            let (ox, oy) = self.origin_pt(i);
            Some((x + ox, y + oy))
        })
    }

    fn pointer(&self) -> Option<(f32, f32)> {
        let i = self.pointer.window()?;
        let (x, y) = self.members[i].pointer()?;
        let (ox, oy) = self.origin_pt(i);
        Some((x + ox, y + oy))
    }

    /// Pointer input at `at` in output points: to the window a press captured, else the one under it.
    fn pointer_input(&mut self, kind: &Kind, at: (f32, f32)) {
        if matches!(kind, Kind::PointerLeave) {
            if let Some(h) = self.pointer.window() { self.members[h].leave(); }
            if !matches!(self.pointer, Pointer::Pressed(_)) { self.pointer = Pointer::Out; }
            return;
        }
        let captured = match self.pointer { Pointer::Pressed(i) if matches!(kind, Kind::Move) || kind.is_up() => Some(i), _ => None };
        let target = captured.or_else(|| self.hit(at));
        if (matches!(kind, Kind::Move) || kind.is_down()) && self.pointer.window() != target && captured.is_none() {
            if let Some(h) = self.pointer.window() { self.members[h].leave(); }
            self.pointer = target.map_or(Pointer::Out, Pointer::Over);
        }
        if kind.is_down() {
            self.pointer = target.map_or(Pointer::Out, Pointer::Pressed);
            match target {
                // A click brings its window to the front with the keyboard, activating the app.
                Some(i) => { self.front(i); if self.can_key(i) { self.focus(Some(i), true); } }
                // A click on the backdrop activates another app.
                None => self.set_active(false),
            }
        }
        if kind.is_up() && let Pointer::Pressed(i) = self.pointer { self.pointer = Pointer::Over(i); }
        if let Some(i) = target { let (ox, oy) = self.origin_pt(i); self.members[i].input(kind, (at.0 - ox, at.1 - oy)); }
    }

    /// A script's file drag goes to the window under it, whether or not that window is key; a
    /// drag that moves off a window leaves it.
    fn file_input(&mut self, step: &crate::tooling::FileStep, at: (f32, f32)) {
        use crate::tooling::FileStep;
        let target = if matches!(step, FileStep::Leave) { self.files.window() } else { self.hit(at) };
        if let Some(old) = self.files.window().filter(|&old| Some(old) != target) {
            self.members[old].input(&Kind::Files(FileStep::Leave), (0.0, 0.0));
        }
        self.files = Files::of(target.filter(|_| matches!(step, FileStep::Hover(_))));
        if let Some(i) = target {
            let (ox, oy) = self.origin_pt(i);
            self.members[i].input(&Kind::Files(step.clone()), (at.0 - ox, at.1 - oy));
        }
    }

    /// The app reopened: every window's `on_reopen` runs, then, unless one handled it or the app
    /// is an accessory, the default shows a window when none does (`reopen::target`) and
    /// activates the app with it in front.
    fn reopen(&mut self, args: &Args, accessory: bool, desktop: &VirtualDesktop, t: f64, opened_on_frame: Option<usize>, selected: &mut Option<usize>) -> Result<(), StartError> {
        let candidates = |desk: &Self| -> Vec<_> { desk.members.iter().map(|m| m.reopen_candidate()).collect() };
        let has_visible = crate::platform::reopen::has_visible(&candidates(self));
        let mut handled = false;
        for m in &mut self.members { handled |= m.reopen_hook(has_visible); }
        if handled || accessory { return Ok(()); }
        // The default sees what the hooks did.
        self.drain(args, desktop, t, opened_on_frame, selected)?;
        if let Some(i) = crate::platform::reopen::target(&candidates(self)) {
            let changes = self.members[i].reopen();
            self.apply(i, changes);
        }
        Ok(())
    }

    /// Window `i`'s frame in output points, whether it shows, and whether it has the keyboard
    /// (never while another app is active).
    fn state(&self, i: usize) -> ([f32; 4], bool, bool) {
        let m = &self.members[i];
        let f = m.frame();
        ([f[0] - self.origin.0, f[1] - self.origin.1, f[2], f[3]], m.visible(), self.focus.focused() == Some(i))
    }

    fn snapshot(&self, i: usize, t: f64) -> WindowFrame {
        let (frame, visible, focused) = self.state(i);
        WindowFrame { t, key: self.members[i].key().to_owned(), frame, visible, focused }
    }
}

/// Renders `windows` composited over the `--desktop` backdrop. `selected` is the window
/// `--scene`, `--tree` and `--trace` describe, or `None` while waiting for `--window KEY` to
/// be opened dynamically via `rune::open_window` (in which case window 0 takes `--scene`).
/// `accessory` is `RunOptions::accessory`: reopening brings back no window.
pub(crate) fn run(windows: Vec<AnyWindowSpec>, mut selected: Option<usize>, args: Args, accessory: bool) -> Result<(), StartError> {
    let _opened = crate::tooling::OpenedGuard::new();
    let launched = crate::time::now();
    let backdrop = args.desktop.clone().expect("--desktop");
    if args.list_scenes {
        return Err(StartError::Headless("--list-scenes lists one window's scenes; drop --desktop".into()));
    }
    let source = crate::tooling::try_read_script(&args).map_err(StartError::Headless)?;
    let script = source.as_ref().map(crate::tooling::try_load_script).transpose().map_err(StartError::Headless)?.unwrap_or_default();
    let timeline = Timeline::of(&args, &script).map_err(StartError::Headless)?;
    let scale = args.scale.unwrap_or(2.0);
    let desktop = crate::tooling::try_desktop(&args, source.as_ref()).map_err(StartError::Headless)?;
    let primary = desktop.primary().frame.map(|v| v as f32);
    let size = args.size.unwrap_or((primary[2], primary[3]));
    let frames_log = Arc::new(std::sync::Mutex::new(Vec::new()));
    crate::tooling::headless_run::publish(crate::tooling::headless_run::HeadlessRun {
        script: args.script.clone(),
        events: script.iter().map(Ev::public).collect(),
        scale,
        fps: timeline.fps,
        size,
        start: timeline.start_frame as f64 * timeline.dt,
        frames: timeline.frames,
        end: timeline.last_frame as f64 * timeline.dt,
        desktop: Some(backdrop.clone()),
        windows: frames_log.clone(),
    });

    let scene_index = selected.unwrap_or(0);
    let mut members: Vec<Box<dyn Member>> = windows.into_iter().enumerate()
        .map(|(i, w)| w.desktop(&args, i == scene_index, scale))
        .collect::<Result<_, _>>()?;
    for m in &mut members { m.start(&desktop); }
    let Timeline { fps, dt, start_frame, frames, snap_frame, tree_frames, last_frame } = timeline;
    let n = members.len();
    let mut desk = Desk {
        members, opened_on_frame: vec![None; n], z: (0..n).collect(), focus: Focus::of(None, true),
        pointer: Pointer::Out, files: Files::None, origin: (primary[0], primary[1]), scale, script_prefs: Default::default(),
    };
    let members = &desk.members;
    desk.z.sort_by_key(|&i| members[i].z_rank());
    let initial = if args.window.is_some() && let Some(sel) = selected && desk.can_key(sel) {
        desk.front(sel);
        Some(sel)
    } else {
        desk.topmost_visible()
    };
    desk.focus(initial, true);
    desk.drain_opened(&args, &desktop, &mut selected, None, true)?;
    if args.window.is_some() && let Some(sel) = selected && desk.can_key(sel) {
        desk.front(sel);
        desk.focus(Some(sel), true);
    }
    let mut trace = selected.and_then(|sel| {
        args.trace.as_ref().map(|p| -> Result<Trace, String> {
            let f = desk.members[sel].frame();
            desk.members[sel].trace_on();
            let mut trace = Trace::try_open(p, (f[2], f[3]), fps, scale)?;
            trace.all = args.trace_all;
            Ok(trace)
        })
    }).transpose().map_err(StartError::Headless)?;

    let t0 = crate::time::now();
    let features = desk.members.iter().fold(wgpu::Features::empty(), |f, m| f | m.features());
    let need_overlay = args.keys.is_some() || args.pointer;
    let initial_gpu = selected.and_then(|i| desk.members[i].take_initial_gpu())
        .or_else(|| desk.members.iter_mut().find_map(|m| m.take_initial_gpu()));
    let (gpu, overlay_renderer) = match initial_gpu {
        Some(gpu) => {
            if gpu.is_lost() {
                return Err(StartError::Headless("the provided GPU device was lost before virtual desktop rendering started".into()));
            }
            let mut renderer = Renderer::try_new_classified(&gpu.device, OFFSCREEN_FORMAT_LINEAR)
                .map_err(|e| StartError::Headless(e.message))?;
            renderer.set_srgb_blend(false);
            (gpu, need_overlay.then_some(renderer))
        }
        None => {
            let (gpu, overlay_renderer) = Gpu::for_headless_setup(features, |gpu| {
                let mut renderer = Renderer::try_new_classified(&gpu.device, OFFSCREEN_FORMAT_LINEAR)
                    .map_err(crate::render::SurfaceSetupError::from_shader)?;
                renderer.set_srgb_blend(false);
                Ok(need_overlay.then_some(renderer))
            }).map_err(|e| StartError::Headless(e.message))?;
            (Arc::new(gpu), overlay_renderer)
        }
    };
    let max = gpu.device.limits().max_texture_dimension_2d;
    let (wp, hp) = pixels(size, scale, max).ok_or_else(|| StartError::Headless(format!(
        "--desktop: the output, {}x{} points at --scale {scale}, must be 1 to {max} pixels a side", size.0, size.1)))?;
    let comp = Composite::try_new(&gpu, &backdrop, (wp, hp)).map_err(StartError::Headless)?;
    let mut writer = crate::tooling::record::Writer::new((wp, hp));
    if let Some(path) = &args.video {
        let cfg = crate::tooling::record::VideoConfig::from_args(&args, false, crate::native_surface::ColorInfo::default());
        writer.video(path, args.video_rate(), &cfg).map_err(StartError::Headless)?;
    }
    let target = Target::new(&gpu.device, wp, hp);
    let mut readback = crate::tooling::record::Readback::with_format(&gpu.device, wp, hp, OFFSCREEN_FORMAT_LINEAR, true, crate::tooling::record::DEPTH);
    let mut in_flight = crate::tooling::record::InFlight::new(crate::tooling::record::DEPTH);
    let mut slots: Vec<Option<Slot>> = (0..desk.members.len()).map(|_| None).collect();
    let mut overlay = overlay_renderer.map(|renderer| -> Result<_, String> {
        let mut ov = crate::input::keycaps::Overlay::try_new(size, scale, args.keys, args.keys_theme, args.pointer)?;
        ov.set_srgb_blend(false);
        Ok((ov, renderer))
    }).transpose().map_err(StartError::Headless)?;
    let dark = args.theme.as_deref() != Some("light");
    let init_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut strip: Vec<Vec<u8>> = Vec::new();
    let crops_px = crate::tooling::crops_px(&args.crops, scale, (wp, hp)).map_err(StartError::Headless)?;
    let gap = (4.0 * scale) as u32;
    let mut frames_written = 0usize;
    let mut pending_sink = selected.and_then(|i| desk.members[i].take_frame_sink())
        .or_else(|| desk.members.iter_mut().find_map(|m| m.take_frame_sink()));
    let (has_video, has_sink) = (writer.has_video(), pending_sink.is_some());
    let mut deliver = |shot: Shot, mut px: Vec<u8>| -> Result<(), StartError> {
        if shot.dump {
            if args.strip.is_some() { strip.push(crate::tooling::tile(&px, wp, hp, &crops_px, gap)); }
            if let Some(dir) = &args.out {
                writer.png(dir.join(format!("frame_{:04}.png", shot.k - start_frame)), px.clone())
                    .map_err(StartError::Headless)?;
            }
        }
        if shot.snap {
            writer.png(args.snap.clone().unwrap(), px.clone()).map_err(StartError::Headless)?;
        }
        if shot.sink {
            if let Some(s) = pending_sink.take() { writer.attach_sink(s).map_err(StartError::Headless)?; }
            let rgba = if shot.video { px.clone() } else { std::mem::take(&mut px) };
            let frame = crate::tooling::CapturedFrame { width: wp, height: hp, scale, index: shot.k - start_frame, time_s: shot.k as f64 * dt, rgba };
            writer.sink_frame(frame).map_err(StartError::Headless)?;
        }
        if shot.video {
            frames_written += 1;
            writer.frame(px).map_err(StartError::Headless)?;
        }
        Ok(())
    };

    // Logs a window's frame when it moves, shows, hides or takes or loses the keyboard.
    let mut recorded: Vec<Option<([f32; 4], bool, bool)>> = vec![None; desk.members.len()];
    let mut record = |desk: &Desk, t: f64| {
        if recorded.len() < desk.members.len() {
            recorded.resize(desk.members.len(), None);
        }
        let mut log = frames_log.lock().unwrap();
        for (i, last) in recorded.iter_mut().enumerate() {
            let now = desk.state(i);
            if *last != Some(now) {
                log.push(desk.snapshot(i, t));
                *last = Some(now);
            }
        }
    };

    // Events at t = 0 find keys and hit elements in a laid-out first frame (see `headless_configured`).
    if script.iter().find(|e| !matches!(e.kind, Kind::Mark(_) | Kind::SelectWindow(_))).is_some_and(|e| e.t <= 1e-9) {
        desk.drain(&args, &desktop, 0.0, None, &mut selected)?;
        for m in &mut desk.members { m.advance(0.0); }
        desk.drain(&args, &desktop, 0.0, None, &mut selected)?;
    }

    let wall = crate::time::now();
    let mut cpu_ms = Vec::new();
    let mut next_ev = 0;
    let mut last_down = (0.0f32, 0.0f32);
    let mut drag_target: Option<(f32, f32)> = None;
    let mut drawn: Vec<(usize, bool, bool)> = Vec::with_capacity(n);
    for k in 0..=last_frame {
        let real_t = k as f64 * dt;
        let frame_start = crate::time::now();
        while next_ev < script.len() && script[next_ev].t <= real_t + 1e-9 {
            let e = &script[next_ev];
            next_ev += 1;
            if e.kind.is_down() { drag_target = None; }
            let (x, y) = match &e.pos {
                Pos::Xy(x, y) => (*x, *y),
                Pos::Key(key) => desk.find(key).ok_or_else(|| StartError::Headless(format!("script: no element with key {key:?} in a visible window")))?,
                Pos::Rel(_, _) if e.kind.at_pointer() => desk.pointer().unwrap_or((0.0, 0.0)),
                Pos::Rel(dx, dy) => (last_down.0 + dx, last_down.1 + dy),
                Pos::Toward(key, f) => {
                    let target = match drag_target {
                        Some(pt) => pt,
                        None => {
                            let pt = desk.find(key).ok_or_else(|| StartError::Headless(format!("script: no element with key {key:?} in a visible window")))?;
                            *drag_target.insert(pt)
                        }
                    };
                    (last_down.0 + (target.0 - last_down.0) * *f, last_down.1 + (target.1 - last_down.1) * *f)
                }
            };
            match &e.kind {
                Kind::Mark(_) | Kind::AwaitKey { .. } => {}
                Kind::SelectWindow(key) => {
                    let idx = desk.members.iter().rposition(|m| !m.finished() && m.key() == key)
                        .ok_or_else(|| StartError::Headless(format!("script: no open window with key {key:?}")))?;
                    if desk.members[idx].visible() { desk.front(idx); }
                    if desk.can_key(idx) { desk.focus(Some(idx), true); }
                }
                Kind::Focus(focused) => desk.set_active(*focused),
                Kind::Reopen => desk.reopen(&args, accessory, &desktop, real_t, Some(k), &mut selected)?,
                Kind::Power(event) => for member in &mut desk.members { member.power_hook(*event); },
                Kind::ClipboardChange => for member in &mut desk.members { member.clipboard_change_hook(); },
                Kind::Prefer(p) => { let patch = crate::tooling::LivePrefs::from_prefer(*p); desk.script_prefs.merge_from(patch); for m in &mut desk.members { m.apply_prefs(patch); } }
                Kind::TextScale(s) => { let patch = crate::tooling::LivePrefs::from_text_scale(*s); desk.script_prefs.merge_from(patch); for m in &mut desk.members { m.apply_prefs(patch); } }
                Kind::CloseRequest => {
                    let i = desk.focus.key().or(selected).unwrap_or(0);
                    desk.members[i].close_requested();
                }
                Kind::QuitRequest(reason) => {
                    let reason = reason.unwrap_or(crate::QuitReason::User);
                    crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
                        for member in &mut desk.members {
                            if member.quit_requested(reason) == Some(crate::QuitResponse::Defer) { break; }
                        }
                    });
                }
                Kind::Shortcut(shortcut) => fire(&desk, |m| m.shortcut(shortcut))
                    .map_err(|e| StartError::Headless(format!("script shortcut: {e}")))?,
                Kind::Menu(item) => fire(&desk, |m| m.menu(item))
                    .map_err(|e| StartError::Headless(format!("script menu: {e}")))?,
                Kind::PopupMenu(picked) => {
                    let open = desk.focus.key().into_iter().chain(desk.z.iter().rev().copied()).find(|&i| desk.members[i].popup_open());
                    let i = open.or(desk.focus.key()).or(selected).unwrap_or(0);
                    desk.members[i].resolve_popup(picked.as_deref())
                        .map_err(|e| StartError::Headless(format!("script pop-up menu: {e}")))?;
                }
                Kind::FileDialog(path) => {
                    let open = desk.focus.key().into_iter().chain(desk.z.iter().rev().copied()).find(|&i| desk.members[i].file_dialog_open());
                    let i = open.or(desk.focus.key()).or(selected).unwrap_or(0);
                    desk.members[i].resolve_file_dialog(path.clone())
                        .map_err(|e| StartError::Headless(format!("script file dialog: {e}")))?;
                }
                Kind::FileDialogFiles(paths) => {
                    let open = desk.focus.key().into_iter().chain(desk.z.iter().rev().copied()).find(|&i| desk.members[i].file_dialog_open());
                    let i = open.or(desk.focus.key()).or(selected).unwrap_or(0);
                    desk.members[i].resolve_file_dialog_files(Some(paths.clone()))
                        .map_err(|e| StartError::Headless(format!("script file dialog: {e}")))?;
                }
                Kind::UserPresence(res) => {
                    let open = desk.focus.key().into_iter().chain(desk.z.iter().rev().copied()).find(|&i| desk.members[i].user_presence_open());
                    let i = open.or(desk.focus.key()).or(selected).unwrap_or(0);
                    desk.members[i].resolve_user_presence(res.clone())
                        .map_err(|e| StartError::Headless(format!("script user presence: {e}")))?;
                }
                // While another app is active, as after a click on the backdrop, keys go to it.
                Kind::Key(..) | Kind::KeyUp(_) | Kind::Physical(_) | Kind::PhysicalKey(..) | Kind::Paste(_) | Kind::Ime(_) | Kind::PointerMotion(..) | Kind::FocusKey { .. } => {
                    if let Some(i) = desk.focus.focused() { desk.members[i].input(&e.kind, (x, y)); }
                }
                Kind::Files(step) => desk.file_input(step, (x, y)),
                &Kind::Resize(dw, dh) => {
                    let i = desk.focus.key().or(selected).unwrap_or(0);
                    desk.members[i].resize_by(dw, dh);
                }
                Kind::OpenUrl(_) => return Err(StartError::Headless("script open_url: a link opens in a single window's run (`--script` without a desktop)".into())),
                Kind::OpenFiles(_) => return Err(StartError::Headless("script open_files: files open in a single window's run (`--script` without a desktop)".into())),
                Kind::Service { .. } => return Err(StartError::Headless("script service: service events run in a single window's run (`--script` without a desktop)".into())),
                // The rest are pointer input.
                kind => {
                    if kind.is_down() { last_down = (x, y); }
                    if kind.is_up() { drag_target = None; }
                    desk.pointer_input(&e.kind, (x, y));
                }
            }
            if let Some((ov, _)) = overlay.as_mut() {
                crate::tooling::feed_keycap_overlay(ov, e, x, y);
            }
            desk.drain_opened(&args, &desktop, &mut selected, Some(k), false)?;
        }
        if args.realtime && desk.run_ready_for_frame(k) {
            desk.drain_opened(&args, &desktop, &mut selected, Some(k), false)?;
        }
        desk.drain(&args, &desktop, real_t, Some(k), &mut selected)?;
        let step = if k == 0 { 0.0 } else { dt };
        for m in &mut desk.members { m.advance(step); }
        // Handlers that ran this frame may show, hide, place, focus or close windows, or update
        // a window that already stepped.
        desk.drain(&args, &desktop, real_t, Some(k), &mut selected)?;
        desk.catch_up(&args, &desktop, real_t, Some(k), &mut selected)?;
        if slots.len() < desk.members.len() {
            slots.resize_with(desk.members.len(), || None);
        }
        if trace.is_none() && let Some(sel) = selected && let Some(p) = &args.trace {
            let f = desk.members[sel].frame();
            desk.members[sel].trace_on();
            let mut tr = Trace::try_open(p, (f[2], f[3]), fps, scale).map_err(StartError::Headless)?;
            tr.all = args.trace_all;
            trace = Some(tr);
        }
        record(&desk, real_t);
        let update_ms = frame_start.elapsed().as_secs_f64() * 1000.0;

        let key = desk.focus.focused();
        drawn.clear();
        for &i in &desk.z {
            let m = &mut desk.members[i];
            if !m.visible() { continue; }
            let f = m.frame();
            let px = (((f[2] * scale).round() as u32).max(1), ((f[3] * scale).round() as u32).max(1));
            if px.0.max(px.1) > max {
                return Err(StartError::Headless(format!("--desktop: window {:?} is {}x{} pixels, over the GPU's {max} a side", m.key(), px.0, px.1)));
            }
            if slots[i].as_ref().is_none_or(|s| s.px != px) { slots[i] = Some(Slot::new(&gpu.device, &comp, px, scale)); }
            let slot = slots[i].as_ref().unwrap();
            m.render(&gpu, slot, px, step, update_ms, frame_start).map_err(StartError::Headless)?;
            let (ox, oy) = desk.origin_px(i);
            let window_opacity = desk.members[i].opacity(); if window_opacity <= 0.0 { continue; }
            let (sigma, offset, opacity) = if key == Some(i) { KEY_SHADOW } else { SHADOW };
            slot.write(&gpu.queue, Uniform {
                origin: [ox, oy], size: [px.0 as f32, px.1 as f32], out_size: [wp as f32, hp as f32],
                shadow_offset: [0.0, offset * scale], mask_size: [slot.mask.0 as f32, slot.mask.1 as f32],
                radius: desk.members[i].radius() * scale, pad: slot.pad as f32, sigma: sigma * scale / DOWN as f32,
                opacity: opacity * window_opacity, window_opacity, _unused: 0.0,
            });
            drawn.push((i, desk.members[i].shadow(), desk.members[i].srgb_blend()));
        }
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        comp.draw(&mut enc, &target, drawn.iter().map(|&(i, shadow, srgb)| (slots[i].as_ref().unwrap(), shadow, srgb)));
        if let Some((ov, ui)) = overlay.as_mut() {
            let app_dark = key.and_then(|i| desk.members[i].backdrop_dark()).unwrap_or(dark);
            let ort = ov.frame(real_t, step, app_dark);
            if !ort.instances.is_empty() {
                ui.set_fade_stops(ort.fade_stops());
                ui.set_element_shaders(ort.element_shaders()); ui.set_layer_masks(ort.layer_masks()); ui.set_layer_motion_blurs(ort.layer_motion_blurs()); ui.set_backdrop_filters(ort.backdrop_filters());
                ui.prepare_ui(&gpu.device, &gpu.queue, &mut ort.text.atlas, &ort.instances, (wp, hp));
                ui.draw_over(&mut enc, &target.view);
            }
        }
        let in_range = k >= start_frame && k < start_frame + frames;
        let shot = Shot {
            k,
            dump: in_range && (args.out.is_some() || args.strip.is_some()) && (k - start_frame).is_multiple_of(args.every),
            video: in_range && has_video,
            sink: in_range && has_sink,
            snap: k == snap_frame && args.snap.is_some(),
        };
        let first_pixels = args.first_pixels && k == 0;
        let want_pixels = shot.dump || shot.video || shot.sink || shot.snap || first_pixels;
        if want_pixels {
            for (shot, px) in readback.try_make_room(&gpu.device).map_err(StartError::Headless)? { deliver(shot, px)?; }
            readback.copy_texture(&mut enc, target.texture(), shot);
        }
        in_flight.push(gpu.queue.submit([enc.finish()]));
        if want_pixels { readback.submitted(); }
        let ms = frame_start.elapsed().as_secs_f64() * 1000.0;
        cpu_ms.push(ms);
        if let (Some(tr), Some(sel)) = (trace.as_mut(), selected) { desk.members[sel].trace(tr, real_t * 1000.0, ms); }
        if first_pixels {
            let done = readback.try_finish(&gpu.device).map_err(StartError::Headless)?;
            in_flight.clear();
            let marker = json!({
                "headless_ms": launched.elapsed().as_secs_f64() * 1000.0, "gpu_init_ms": init_ms, "frame_cpu_ms": ms,
                "pixel_bytes": done.last().map_or(0, |(_, px)| px.len()),
            });
            println!("rune-first-pixels {marker}");
            for (shot, px) in done { deliver(shot, px)?; }
        } else if want_pixels {
            for (shot, px) in readback.try_ready(&gpu.device).map_err(StartError::Headless)? { deliver(shot, px)?; }
        }
        in_flight.pace(&gpu.device);
        if let Some(base) = &args.tree {
            let at_snap = k == snap_frame;
            let has_extra = tree_frames.iter().any(|&(f, _)| f == k);
            if at_snap || has_extra {
                let Some(sel) = selected else {
                    return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
                };
                let mut tree = desk.members[sel].tree(real_t);
                tree["windows"] = (0..desk.members.len()).map(|i| {
                    let f = desk.snapshot(i, real_t);
                    json!({ "key": f.key, "frame": f.frame, "visible": f.visible, "focused": f.focused })
                }).collect();
                crate::tooling::apply_tree_hook(&mut tree);
                let text = serde_json::to_string_pretty(&tree).unwrap();
                if at_snap {
                    crate::tooling::try_write_tree_file(base, &text).map_err(StartError::Headless)?;
                }
                for &(frame, idx) in &tree_frames {
                    if frame == k {
                        crate::tooling::try_write_tree_file(&crate::tooling::tree_at_path(base, idx), &text)
                            .map_err(StartError::Headless)?;
                    }
                }
            }
        }
    }
    if args.window.is_some() && selected.is_none() {
        return Err(StartError::Headless(format!("no window {:?}; use --list-windows", args.window.as_deref().unwrap_or(""))));
    }
    for (shot, px) in readback.try_finish(&gpu.device).map_err(StartError::Headless)? { deliver(shot, px)?; }
    for m in &mut desk.members { m.flush_interaction(); }
    drop(deliver);
    if let Some(video) = writer.finish().map_err(StartError::Headless)? {
        eprintln!("rune: wrote {} ({frames_written} frames at {fps} fps)", video.display());
    }
    rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely()).ok();
    if let Some(p) = &args.strip {
        crate::tooling::write_strip(p, &strip, (wp, hp), &crops_px, gap, args.cols).map_err(StartError::Headless)?;
    }
    let wall = wall.elapsed().as_secs_f64();
    let mean = cpu_ms.iter().sum::<f64>() / cpu_ms.len() as f64;
    eprintln!("rune: desktop of {} windows, {} frames in {wall:.2} s wall, gpu init {init_ms:.1} ms, frame cpu mean {mean:.3} ms", desk.members.len(), last_frame + 1);
    for m in &mut desk.members {
        if let Some(s) = m.summary(&gpu.device) { eprintln!("{s}"); }
    }
    Ok(())
}

/// Sends a shortcut or menu pick to the key window's app, else the first other app that knows it.
fn fire<E>(desk: &Desk, f: impl Fn(&dyn Member) -> Result<(), E>) -> Result<(), E> {
    let key = desk.focus.key();
    let order = key.into_iter().chain(desk.z.iter().rev().copied().filter(|&i| Some(i) != key));
    let mut first = None;
    for i in order {
        match f(desk.members[i].as_ref()) {
            Ok(()) => return Ok(()),
            Err(e) => { first.get_or_insert(e); }
        }
    }
    first.map_or(Ok(()), Err)
}

