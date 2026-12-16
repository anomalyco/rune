pub use rune_el::haptics::{Haptic, HapticOutcome, ImpactStrength};
pub(crate) use rune_el::haptics::Haptics;
#[cfg(test)]
pub(crate) use rune_el::haptics::{
    CooldownEffect, CooldownEvent, CooldownState, MAX_PENDING, step_cooldown,
};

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


#[cfg(test)]
#[path = "haptics_tests.rs"]
mod tests;
