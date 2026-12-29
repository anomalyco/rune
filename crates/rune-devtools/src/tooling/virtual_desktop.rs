//! `--desktop BACKDROP.png`: a headless run of every window an app makes, each drawn at its
//! placed frame with rounded corners and a soft shadow over a backdrop, as a screen recording of
//! the app would show them. Each window renders into its own texture with its own state; one
//! pass composites them in z-order.

use crate::desktop::displays::VirtualDesktop;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::render::Gpu;
use crate::tooling::headless_run::WindowFrame;
use crate::tooling::{Args, Kind, StartError};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::tooling::Trace;

#[doc(hidden)] pub mod composite;
#[doc(hidden)] pub mod displays;
#[doc(hidden)] pub mod frames;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] #[doc(hidden)] pub mod overlay;
#[doc(hidden)] pub mod shared;
#[doc(hidden)] pub mod window;

use composite::Slot;
#[doc(hidden)] pub use frames::run;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))] #[doc(hidden)] pub use overlay::DesktopOverlay;
#[doc(hidden)] pub use window::{AnyWindowSpecDesktopExt, Changes, Member, Window};

/// Bound on rounds of windows asking things of each other within one frame.
#[doc(hidden)] pub const PASSES: usize = 8;

/// The windows, back to front, and which has the keyboard.
#[doc(hidden)] pub struct Desk {
    #[doc(hidden)] pub members: Vec<Box<dyn Member>>,
    /// Frame index on which each dynamically opened window was added (`None` for initial windows).
    #[doc(hidden)] pub opened_on_frame: Vec<Option<usize>>,
    /// Indices into `members`, bottom first.
    #[doc(hidden)] pub z: Vec<usize>,
    #[doc(hidden)] pub focus: Focus,
    #[doc(hidden)] pub pointer: Pointer,
    #[doc(hidden)] pub files: Files,
    /// Output origin in global points, and points to pixels.
    #[doc(hidden)] pub origin: (f32, f32),
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub clipboard: rune_transfer::clipboard::MemoryClipboard,
    #[doc(hidden)] pub script_prefs: crate::tooling::LivePrefs,
}

/// Which window has the keyboard. Only the key window of a frontmost app has focus, and the
/// key window is kept while the app is behind, so the window it comes back with still knows.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Focus {
    /// No window is key; `active` says the app is still frontmost, so the next window to take
    /// the keyboard knows whether it has focus.
    None { active: bool },
    Key { i: usize, active: bool },
}

impl Focus {
    #[doc(hidden)] pub fn of(key: Option<usize>, active: bool) -> Self {
        key.map_or(Focus::None { active }, |i| Focus::Key { i, active })
    }

    /// The window the app makes key again when it comes back, and which a pop-up menu, a file
    /// dialog and a shortcut try first.
    #[doc(hidden)] pub fn key(self) -> Option<usize> {
        match self { Focus::None { .. } => None, Focus::Key { i, .. } => Some(i) }
    }

    /// The window that has the keyboard now: the key window while the app is frontmost.
    #[doc(hidden)] pub fn focused(self) -> Option<usize> {
        match self { Focus::Key { i, active: true } => Some(i), _ => None }
    }

    #[doc(hidden)] pub fn active(self) -> bool {
        match self { Focus::None { active } | Focus::Key { active, .. } => active }
    }
}

/// The window a script's file drag is over.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Files { None, Over(usize) }

impl Files {
    #[doc(hidden)] pub fn of(window: Option<usize>) -> Self { window.map_or(Files::None, Files::Over) }
    #[doc(hidden)] pub fn window(self) -> Option<usize> {
        match self { Files::None => None, Files::Over(i) => Some(i) }
    }
}

/// Which window the pointer is over.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum Pointer {
    /// Over the backdrop, or no window yet.
    Out,
    Over(usize),
    /// A press on the window captured the pointer: moves and the release go to it, wherever
    /// the pointer is, until the release.
    Pressed(usize),
}

impl Pointer {
    #[doc(hidden)] pub fn window(self) -> Option<usize> {
        match self { Pointer::Out => None, Pointer::Over(i) | Pointer::Pressed(i) => Some(i) }
    }
}

impl Desk {
    #[doc(hidden)] pub fn focus(&mut self, key: Option<usize>, active: bool) {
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
    #[doc(hidden)] pub fn set_active(&mut self, active: bool) { self.focus(self.focus.key(), active); }

    /// Brings `i` to the front of its level; always-on-top windows stay above the rest.
    #[doc(hidden)] pub fn front(&mut self, i: usize) {
        self.z.retain(|&j| j != i);
        self.z.push(i);
        let members = &self.members;
        rune_core::sort::sort_by_u64_key_stable(&mut self.z, |&j| u64::from(members[j].z_rank()));
    }

    /// The window that gets the keyboard when no window asks for it: the topmost visible one
    /// that takes clicks.
    #[doc(hidden)] pub fn topmost_visible(&self) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| self.can_key(i))
    }

    /// Whether window `i` can have the keyboard: it shows and takes clicks.
    #[doc(hidden)] pub fn can_key(&self, i: usize) -> bool {
        self.members[i].can_key()
    }

    #[doc(hidden)] pub fn apply(&mut self, i: usize, changes: Changes) {
        if changes.front && self.members[i].visible() { self.front(i); }
        if changes.keys && self.can_key(i) { self.focus(Some(i), true); }
        if changes.release_keys && self.focus.key() == Some(i) { self.focus(None, self.focus.active()); }
    }

    /// A hidden window lets go of the pointer, and a hidden key window hands the keyboard to
    /// the topmost visible one.
    #[doc(hidden)] pub fn settle_key(&mut self) {
        if self.pointer.window().is_some_and(|i| !self.members[i].visible()) { self.pointer = Pointer::Out; }
        if self.focus.key().is_some_and(|k| self.can_key(k)) { return; }
        let next = self.topmost_visible();
        if next != self.focus.key() { self.focus(next, self.focus.active()); }
    }

    /// Hosts any windows queued through `rune::open_window`, rejecting empty or already-open
    /// keys just like windowed mode. Updates `selected` when a newly opened window matches
    /// `--window KEY`.
    #[doc(hidden)] pub fn has_pending_opens(&self) -> bool {
        crate::windows::has_opened()
            || self.members.iter().any(|m| !m.finished() && (m.has_pending_shared_windows() || m.has_pending_overlays()))
    }

    #[doc(hidden)] pub fn drain_opened(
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
                member.use_clipboard(&self.clipboard);
                if is_target && args.tree.is_some() { member.enable_key_warnings(); }
                member.start(desktop);
                let idx = self.members.len();
                let visible = member.visible();
                self.members.push(member);
                self.opened_on_frame.push(opened_on_frame);
                self.z.push(idx);
                let members = &self.members;
                rune_core::sort::sort_by_u64_key_stable(&mut self.z, |&j| {
                    u64::from(members[j].z_rank())
                });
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
    #[doc(hidden)] pub fn run_ready_for_frame(&mut self, k: usize) -> bool {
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
    #[doc(hidden)] pub fn drain(&mut self, args: &Args, desktop: &VirtualDesktop, t: f64, opened_on_frame: Option<usize>, selected: &mut Option<usize>) -> Result<(), StartError> {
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
    #[doc(hidden)] pub fn catch_up(&mut self, args: &Args, desktop: &VirtualDesktop, t: f64, opened_on_frame: Option<usize>, selected: &mut Option<usize>) -> Result<(), StartError> {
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
    #[doc(hidden)] pub fn origin_px(&self, i: usize) -> (f32, f32) {
        let f = self.members[i].frame();
        (((f[0] - self.origin.0) * self.scale).round(), ((f[1] - self.origin.1) * self.scale).round())
    }

    #[doc(hidden)] pub fn origin_pt(&self, i: usize) -> (f32, f32) {
        let (x, y) = self.origin_px(i);
        (x / self.scale, y / self.scale)
    }

    #[doc(hidden)] pub fn hit(&self, (x, y): (f32, f32)) -> Option<usize> {
        self.z.iter().rev().copied().find(|&i| {
            let m = &self.members[i];
            let (ox, oy) = self.origin_pt(i);
            let f = m.frame();
            m.visible() && m.opacity() > 0.0 && x >= ox && y >= oy && x < ox + f[2] && y < oy + f[3] && m.hit_local((x - ox, y - oy))
        })
    }

    /// The element's centre in output points: the key window first, then front to back.
    #[doc(hidden)] pub fn find(&self, key: &str) -> Option<(f32, f32)> {
        let order = self.focus.key().into_iter().chain(self.z.iter().rev().copied().filter(|&i| Some(i) != self.focus.key()));
        order.filter(|&i| self.members[i].visible()).find_map(|i| {
            let (x, y) = self.members[i].find(key)?;
            let (ox, oy) = self.origin_pt(i);
            Some((x + ox, y + oy))
        })
    }

    #[doc(hidden)] pub fn pointer(&self) -> Option<(f32, f32)> {
        let i = self.pointer.window()?;
        let (x, y) = self.members[i].pointer()?;
        let (ox, oy) = self.origin_pt(i);
        Some((x + ox, y + oy))
    }

    /// Pointer input at `at` in output points: to the window a press captured, else the one under it.
    #[doc(hidden)] pub fn pointer_input(&mut self, kind: &Kind, at: (f32, f32)) {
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
    #[doc(hidden)] pub fn file_input(&mut self, step: &crate::tooling::FileStep, at: (f32, f32)) {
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
    #[doc(hidden)] pub fn reopen(&mut self, args: &Args, accessory: bool, desktop: &VirtualDesktop, t: f64, opened_on_frame: Option<usize>, selected: &mut Option<usize>) -> Result<(), StartError> {
        let candidates = |desk: &Self| -> Vec<_> { desk.members.iter().map(|m| m.reopen_candidate()).collect() };
        let before = candidates(self);
        let has_visible = crate::platform::reopen::has_visible(&before);
        let mut handled = false;
        for m in &mut self.members { handled |= m.reopen_hook(has_visible); }
        if handled || accessory { return Ok(()); }
        // The default sees what the hooks did.
        self.drain(args, desktop, t, opened_on_frame, selected)?;
        if let Some(i) = crate::platform::reopen::target_after_hooks(&before, &candidates(self)) {
            let changes = self.members[i].reopen();
            self.apply(i, changes);
        }
        Ok(())
    }

    /// Window `i`'s frame in output points, whether it shows, and whether it has the keyboard
    /// (never while another app is active).
    #[doc(hidden)] pub fn state(&self, i: usize) -> ([f32; 4], bool, bool) {
        let m = &self.members[i];
        let f = m.frame();
        ([f[0] - self.origin.0, f[1] - self.origin.1, f[2], f[3]], m.visible(), self.focus.focused() == Some(i))
    }

    #[doc(hidden)] pub fn snapshot(&self, i: usize, t: f64) -> WindowFrame {
        let (frame, visible, focused) = self.state(i);
        WindowFrame::from_parts(t, self.members[i].key().to_owned(), frame, visible, focused)
    }
}
