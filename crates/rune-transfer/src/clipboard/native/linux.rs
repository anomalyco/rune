//! Native clipboard backend selection and dispatch on Unix desktops.

use std::sync::Arc;

use zeroize::Zeroizing;

use crate::clipboard::wayland::DataControlBoard;
#[cfg(x11)]
use crate::clipboard::x11::wire::X11Board;
use crate::clipboard::{Backend, ClipboardContent, ClipboardOffer, ClipboardWrite};

pub(super) enum LinuxBoard {
    Wayland(DataControlBoard),
    #[cfg(x11)]
    X11(X11Board),
    #[cfg(x11)]
    Arboard(arboard::Clipboard),
}

impl LinuxBoard {
    pub(super) fn open() -> Option<Self> {
        if let Some(wl) = DataControlBoard::open() {
            return Some(Self::Wayland(wl));
        }
        #[cfg(x11)]
        {
            if let Some(x) = X11Board::open() {
                return Some(Self::X11(x));
            }
            if let Ok(ab) = arboard::Clipboard::new() {
                return Some(Self::Arboard(ab));
            }
        }
        DataControlBoard::window_device().map(Self::Wayland)
    }
}

impl Backend for LinuxBoard {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.write(copy),
            #[cfg(x11)]
            Self::X11(b) => b.write(copy),
            #[cfg(x11)]
            Self::Arboard(b) => b.write(copy),
        }
    }
    fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::X11(b) => b.write_offer(offer, secret),
            #[cfg(x11)]
            Self::Arboard(b) => b.write_offer(offer, secret),
        }
    }
    fn text(&mut self) -> Option<Zeroizing<String>> {
        match self {
            Self::Wayland(b) => b.text(),
            #[cfg(x11)]
            Self::X11(b) => b.text(),
            #[cfg(x11)]
            Self::Arboard(b) => b.text(),
        }
    }
    fn content(&mut self, all: bool) -> Option<ClipboardContent> {
        match self {
            Self::Wayland(b) => b.content(all),
            #[cfg(x11)]
            Self::X11(b) => b.content(all),
            #[cfg(x11)]
            Self::Arboard(b) => b.content(all),
        }
    }
    fn available_formats(&mut self) -> Vec<String> {
        match self {
            Self::Wayland(b) => b.available_formats(),
            #[cfg(x11)]
            Self::X11(b) => b.available_formats(),
            #[cfg(x11)]
            Self::Arboard(b) => b.available_formats(),
        }
    }
    fn read_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_format(mime),
            #[cfg(x11)]
            Self::Arboard(b) => b.read_format(mime),
        }
    }
    fn primary_text(&mut self) -> Option<String> {
        match self {
            Self::Wayland(b) => b.primary_text(),
            #[cfg(x11)]
            Self::X11(b) => b.primary_text(),
            #[cfg(x11)]
            Self::Arboard(b) => b.primary_text(),
        }
    }
    fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
        match self {
            Self::Wayland(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::X11(b) => b.read_primary_format(mime),
            #[cfg(x11)]
            Self::Arboard(b) => b.read_primary_format(mime),
        }
    }
    fn revision(&self) -> Option<u64> {
        match self {
            Self::Wayland(b) => b.revision(),
            #[cfg(x11)]
            Self::X11(b) => b.revision(),
            #[cfg(x11)]
            Self::Arboard(b) => b.revision(),
        }
    }
    fn clear(&mut self) -> Result<(), String> {
        match self {
            Self::Wayland(b) => b.clear(),
            #[cfg(x11)]
            Self::X11(b) => b.clear(),
            #[cfg(x11)]
            Self::Arboard(b) => Backend::clear(b),
        }
    }
    fn handles_own_lost_notice(&self) -> bool {
        match self {
            Self::Wayland(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::X11(b) => b.handles_own_lost_notice(),
            #[cfg(x11)]
            Self::Arboard(b) => b.handles_own_lost_notice(),
        }
    }
    fn holds_selection(&self) -> bool {
        match self {
            Self::Wayland(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::X11(b) => b.holds_selection(),
            #[cfg(x11)]
            Self::Arboard(b) => b.holds_selection(),
        }
    }
    fn set_ownership_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        match self {
            Self::Wayland(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::X11(b) => b.set_ownership_wake(wake),
            #[cfg(x11)]
            Self::Arboard(b) => b.set_ownership_wake(wake),
        }
    }
    fn is_alive(&self) -> bool {
        match self {
            Self::Wayland(b) => b.is_alive(),
            #[cfg(x11)]
            Self::X11(b) => b.is_alive(),
            #[cfg(x11)]
            Self::Arboard(b) => b.is_alive(),
        }
    }
}
