pub use rune_el::haptics::{Haptic, HapticOutcome, ImpactStrength};
pub(crate) use rune_el::haptics::{COOLDOWN_SECS, CooldownEffect, CooldownEvent, CooldownState, Haptics, MAX_PENDING, step_cooldown};

/// Drains pending haptics for a desktop, overlay or web host. When `play` is true on a live
/// macOS window/overlay (`rt.host.open_urls_natively`), performs them via
/// `NSHapticFeedbackManager`; otherwise (hidden/covered/prewarm/scripted frames, Windows, Linux,
/// Web) discards them with zero heap allocation.
#[inline]
pub(crate) fn flush_live(rt: &mut crate::runtime::RuntimeCore, play: bool) {
    if rt.host.haptics.is_empty() {
        return;
    }
    #[cfg(target_os = "macos")]
    if play && rt.host.open_urls_natively {
        rt.host.haptics.drain_into(crate::platform::macos::haptics::perform);
        return;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = play;
    rt.host.haptics.clear();
}

/// Test seam mirroring [`flush_live`] so headless and macOS unit tests verify visible dispatch
/// vs hidden/covered/scripted discard without touching hardware.
#[cfg(test)]
pub(crate) fn flush_with(
    rt: &mut crate::runtime::RuntimeCore,
    play: bool,
    mut perform: impl FnMut(Haptic),
) {
    if rt.host.haptics.is_empty() {
        return;
    }
    if play && rt.host.open_urls_natively {
        rt.host.haptics.drain_into(&mut perform);
    } else {
        rt.host.haptics.clear();
    }
}


impl<S: 'static> crate::Runtime<S> {
    /// Takes the haptics handlers asked for since the last call, oldest first: for an
    /// embedding host to play after each frame, and for headless tests to assert on.
    ///
    /// At most 32 requests are kept (oldest dropped first), with a 30 ms same-kind cooldown on
    /// the runtime clock. Shown macOS windows and overlays drain and play them automatically via
    /// `NSHapticFeedbackManager`; Android's `RuneView` drains and plays them after each drawn
    /// frame via `View.performHapticFeedback`; Windows, Linux and Web windows drain and discard
    /// them.
    ///
    /// ```
    /// # use rune::{Env, Haptic, Runtime, el};
    /// let mut rt = Runtime::new((), |_, _| el().size(10.0, 10.0), (10.0, 10.0), Env::default());
    /// rt.frame(0.0);
    /// rt.update(|_, tx| tx.haptic(Haptic::Selection));
    /// assert_eq!(rt.take_haptics(), [Haptic::Selection]);
    /// assert!(rt.take_haptics().is_empty());
    /// ```
    pub fn take_haptics(&mut self) -> Vec<Haptic> { self.core_mut().host.haptics.take() }
}

#[cfg(test)]
#[path = "haptics_tests.rs"]
mod tests;
