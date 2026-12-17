#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)]
use crate::*;
pub use rune_el::input::key_table::*;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn key_from_winit(n: winit::keyboard::NamedKey) -> Option<crate::edit::Key> {
    use winit::keyboard::NamedKey as W;
    use rune_el::input::key_table::NamedKey as R;
    if n == W::Space { return Some(crate::edit::Key::Text(" ".into())); }
    let f = match n {
        W::F1 => Some(1), W::F2 => Some(2), W::F3 => Some(3), W::F4 => Some(4),
        W::F5 => Some(5), W::F6 => Some(6), W::F7 => Some(7), W::F8 => Some(8),
        W::F9 => Some(9), W::F10 => Some(10), W::F11 => Some(11), W::F12 => Some(12),
        W::F13 => Some(13), W::F14 => Some(14), W::F15 => Some(15), W::F16 => Some(16),
        W::F17 => Some(17), W::F18 => Some(18), W::F19 => Some(19), W::F20 => Some(20),
        W::F21 => Some(21), W::F22 => Some(22), W::F23 => Some(23), W::F24 => Some(24),
        _ => None,
    };
    if let Some(i) = f { return Some(crate::edit::Key::Function(i)); }
    let mapped = match n {
        W::Enter => R::Enter, W::Tab => R::Tab, W::Escape => R::Escape,
        W::Backspace => R::Backspace, W::Delete => R::Delete, W::Insert => R::Insert,
        W::Home => R::Home, W::End => R::End, W::PageUp => R::PageUp, W::PageDown => R::PageDown,
        W::ArrowLeft => R::ArrowLeft, W::ArrowRight => R::ArrowRight,
        W::ArrowUp => R::ArrowUp, W::ArrowDown => R::ArrowDown,
        W::ContextMenu => R::ContextMenu, W::PrintScreen => R::PrintScreen,
        W::CapsLock => R::CapsLock, W::NumLock => R::NumLock, W::ScrollLock => R::ScrollLock,
        W::ModeChange => R::ModeChange, W::GroupNext => R::GroupNext, W::Pause => R::Pause,
        W::MediaPlayPause => R::MediaPlayPause, W::MediaPlay => R::MediaPlay,
        W::MediaPause => R::MediaPause, W::MediaTrackNext => R::MediaTrackNext,
        W::MediaTrackPrevious => R::MediaTrackPrevious, W::MediaStop => R::MediaStop,
        W::MediaFastForward => R::MediaFastForward, W::MediaRewind => R::MediaRewind,
        W::BrowserBack => R::BrowserBack, W::BrowserForward => R::BrowserForward,
        _ => return None,
    };
    NAMED_KEYS.iter().find(|k| k.winit == mapped).map(|k| k.key.clone())
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn key_from_named(n: rune_el::input::key_table::NamedKey) -> Option<crate::edit::Key> {
    NAMED_KEYS.iter().find(|k| k.winit == n).map(|k| k.key.clone())
}

#[cfg(all(any(test, feature = "test-hooks"), not(any(target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub const WINIT_FUNCTION_KEYS: [winit::keyboard::NamedKey; 24] = {
    use winit::keyboard::NamedKey as W;
    [
        W::F1, W::F2, W::F3, W::F4, W::F5, W::F6, W::F7, W::F8,
        W::F9, W::F10, W::F11, W::F12, W::F13, W::F14, W::F15, W::F16,
        W::F17, W::F18, W::F19, W::F20, W::F21, W::F22, W::F23, W::F24,
    ]
};
