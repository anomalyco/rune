//! Core X11 `xproto` enums, bitmasks, aux builders, events, and reply types.

use core::ops::{BitAnd, BitOr, BitOrAssign};

pub type Window = u32;
pub type Pixmap = u32;
pub type Cursor = u32;
pub type Font = u32;
pub type Gcontext = u32;
pub type Colormap = u32;
pub type Atom = u32;
pub type Drawable = u32;
pub type Visualid = u32;
pub type Timestamp = u32;
pub type Keycode = u8;
pub type Keysym = u32;

pub use super::super::setup::{Depth, Format, ImageOrder, Screen, Setup, VisualClass, Visualtype};

pub const KEY_PRESS_EVENT: u8 = 2;
pub const KEY_RELEASE_EVENT: u8 = 3;
pub const BUTTON_PRESS_EVENT: u8 = 4;
pub const BUTTON_RELEASE_EVENT: u8 = 5;
pub const MOTION_NOTIFY_EVENT: u8 = 6;
pub const ENTER_NOTIFY_EVENT: u8 = 7;
pub const LEAVE_NOTIFY_EVENT: u8 = 8;
pub const FOCUS_IN_EVENT: u8 = 9;
pub const FOCUS_OUT_EVENT: u8 = 10;
pub const EXPOSE_EVENT: u8 = 12;
pub const VISIBILITY_NOTIFY_EVENT: u8 = 15;
pub const CREATE_NOTIFY_EVENT: u8 = 16;
pub const DESTROY_NOTIFY_EVENT: u8 = 17;
pub const UNMAP_NOTIFY_EVENT: u8 = 18;
pub const MAP_NOTIFY_EVENT: u8 = 19;
pub const REPARENT_NOTIFY_EVENT: u8 = 21;
pub const CONFIGURE_NOTIFY_EVENT: u8 = 22;
pub const PROPERTY_NOTIFY_EVENT: u8 = 28;
pub const SELECTION_CLEAR_EVENT: u8 = 29;
pub const SELECTION_REQUEST_EVENT: u8 = 30;
pub const SELECTION_NOTIFY_EVENT: u8 = 31;
pub const CLIENT_MESSAGE_EVENT: u8 = 33;
pub const MAPPING_NOTIFY_EVENT: u8 = 34;

/// Predefined X11 core atoms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct AtomEnum(pub u32);

impl AtomEnum {
    pub const NONE: Self = Self(0);
    pub const ANY: Self = Self(0);
    pub const PRIMARY: Self = Self(1);
    pub const SECONDARY: Self = Self(2);
    pub const ATOM: Self = Self(4);
    pub const BITMAP: Self = Self(5);
    pub const CARDINAL: Self = Self(6);
    pub const COLORMAP: Self = Self(7);
    pub const CURSOR: Self = Self(8);
    pub const DRAWABLE: Self = Self(17);
    pub const FONT: Self = Self(18);
    pub const INTEGER: Self = Self(19);
    pub const PIXMAP: Self = Self(20);
    pub const RESOURCE_MANAGER: Self = Self(23);
    pub const STRING: Self = Self(31);
    pub const VISUALID: Self = Self(32);
    pub const WINDOW: Self = Self(33);
    pub const WM_COMMAND: Self = Self(34);
    pub const WM_HINTS: Self = Self(35);
    pub const WM_CLIENT_MACHINE: Self = Self(36);
    pub const WM_ICON_NAME: Self = Self(37);
    pub const WM_ICON_SIZE: Self = Self(38);
    pub const WM_NAME: Self = Self(39);
    pub const WM_NORMAL_HINTS: Self = Self(40);
    pub const WM_SIZE_HINTS: Self = Self(41);
    pub const WM_ZOOM_HINTS: Self = Self(42);
    pub const WM_CLASS: Self = Self(67);
    pub const WM_TRANSIENT_FOR: Self = Self(68);
}

impl From<AtomEnum> for u32 {
    #[inline]
    fn from(a: AtomEnum) -> Self {
        a.0
    }
}

/// Core X11 `EventMask` bitflags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventMask(pub u32);

impl EventMask {
    pub const NO_EVENT: Self = Self(0);
    pub const KEY_PRESS: Self = Self(1 << 0);
    pub const KEY_RELEASE: Self = Self(1 << 1);
    pub const BUTTON_PRESS: Self = Self(1 << 2);
    pub const BUTTON_RELEASE: Self = Self(1 << 3);
    pub const ENTER_WINDOW: Self = Self(1 << 4);
    pub const LEAVE_WINDOW: Self = Self(1 << 5);
    pub const POINTER_MOTION: Self = Self(1 << 6);
    pub const POINTER_MOTION_HINT: Self = Self(1 << 7);
    pub const BUTTON1_MOTION: Self = Self(1 << 8);
    pub const BUTTON2_MOTION: Self = Self(1 << 9);
    pub const BUTTON3_MOTION: Self = Self(1 << 10);
    pub const BUTTON4_MOTION: Self = Self(1 << 11);
    pub const BUTTON5_MOTION: Self = Self(1 << 12);
    pub const BUTTON_MOTION: Self = Self(1 << 13);
    pub const KEYMAP_STATE: Self = Self(1 << 14);
    pub const EXPOSURE: Self = Self(1 << 15);
    pub const VISIBILITY_CHANGE: Self = Self(1 << 16);
    pub const STRUCTURE_NOTIFY: Self = Self(1 << 17);
    pub const RESIZE_REDIRECT: Self = Self(1 << 18);
    pub const SUBSTRUCTURE_NOTIFY: Self = Self(1 << 19);
    pub const SUBSTRUCTURE_REDIRECT: Self = Self(1 << 20);
    pub const FOCUS_CHANGE: Self = Self(1 << 21);
    pub const PROPERTY_CHANGE: Self = Self(1 << 22);
    pub const COLOR_MAP_CHANGE: Self = Self(1 << 23);
    pub const OWNER_GRAB_BUTTON: Self = Self(1 << 24);

    #[inline]
    pub const fn bits(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

impl BitOr for EventMask {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for EventMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for EventMask {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

impl From<EventMask> for u32 {
    #[inline]
    fn from(m: EventMask) -> Self {
        m.0
    }
}

/// Core X11 `KeyButMask` modifier & pointer button mask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyButMask(pub u16);

impl KeyButMask {
    pub const SHIFT: Self = Self(1 << 0);
    pub const LOCK: Self = Self(1 << 1);
    pub const CONTROL: Self = Self(1 << 2);
    pub const MOD1: Self = Self(1 << 3);
    pub const MOD2: Self = Self(1 << 4);
    pub const MOD3: Self = Self(1 << 5);
    pub const MOD4: Self = Self(1 << 6);
    pub const MOD5: Self = Self(1 << 7);
    pub const BUTTON1: Self = Self(1 << 8);
    pub const BUTTON2: Self = Self(1 << 9);
    pub const BUTTON3: Self = Self(1 << 10);
    pub const BUTTON4: Self = Self(1 << 11);
    pub const BUTTON5: Self = Self(1 << 12);

    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }
}

impl BitOr for KeyButMask {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for KeyButMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl From<u16> for KeyButMask {
    #[inline]
    fn from(v: u16) -> Self {
        Self(v)
    }
}

impl From<KeyButMask> for u16 {
    #[inline]
    fn from(m: KeyButMask) -> Self {
        m.0
    }
}

/// Core X11 `ModMask` (modifiers for `GrabKey` / `UngrabKey` / XKB state).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModMask(pub u16);

impl ModMask {
    pub const SHIFT: Self = Self(1 << 0);
    pub const LOCK: Self = Self(1 << 1);
    pub const CONTROL: Self = Self(1 << 2);
    pub const M1: Self = Self(1 << 3);
    pub const M2: Self = Self(1 << 4);
    pub const M3: Self = Self(1 << 5);
    pub const M4: Self = Self(1 << 6);
    pub const M5: Self = Self(1 << 7);
    pub const ANY: Self = Self(1 << 15);
}

impl BitOr for ModMask {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl From<u16> for ModMask {
    #[inline]
    fn from(v: u16) -> Self {
        Self(v)
    }
}

impl From<u8> for ModMask {
    #[inline]
    fn from(v: u8) -> Self {
        Self(u16::from(v))
    }
}

impl From<ModMask> for u16 {
    #[inline]
    fn from(m: ModMask) -> Self {
        m.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PropMode(pub u8);
impl PropMode {
    pub const REPLACE: Self = Self(0);
    pub const PREPEND: Self = Self(1);
    pub const APPEND: Self = Self(2);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Property(pub u8);
impl Property {
    pub const NEW_VALUE: Self = Self(0);
    pub const DELETE: Self = Self(1);
}

/// Core X11 `MappingNotify` `request` values (X11 protocol §11).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Mapping(pub u8);
impl Mapping {
    pub const MODIFIER: Self = Self(0);
    pub const KEYBOARD: Self = Self(1);
    pub const POINTER: Self = Self(2);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct WindowClass(pub u16);
impl WindowClass {
    pub const COPY_FROM_PARENT: Self = Self(0);
    pub const INPUT_OUTPUT: Self = Self(1);
    pub const INPUT_ONLY: Self = Self(2);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MapState(pub u8);
impl MapState {
    pub const UNMAPPED: Self = Self(0);
    pub const UNVIEWABLE: Self = Self(1);
    pub const VIEWABLE: Self = Self(2);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct InputFocus(pub u8);
impl InputFocus {
    pub const NONE: Self = Self(0);
    pub const POINTER_ROOT: Self = Self(1);
    pub const PARENT: Self = Self(2);
    pub const FOLLOW_KEYBOARD: Self = Self(3);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct StackMode(pub u8);
impl StackMode {
    pub const ABOVE: Self = Self(0);
    pub const BELOW: Self = Self(1);
    pub const TOP_IF: Self = Self(2);
    pub const BOTTOM_IF: Self = Self(3);
    pub const OPPOSITE: Self = Self(4);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GrabMode(pub u8);
impl GrabMode {
    pub const SYNC: Self = Self(0);
    pub const ASYNC: Self = Self(1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GrabStatus(pub u8);
impl GrabStatus {
    pub const SUCCESS: Self = Self(0);
    pub const ALREADY_GRABBED: Self = Self(1);
    pub const INVALID_TIME: Self = Self(2);
    pub const NOT_VIEWABLE: Self = Self(3);
    pub const FROZEN: Self = Self(4);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Allow(pub u8);
impl Allow {
    pub const ASYNC_POINTER: Self = Self(0);
    pub const SYNC_POINTER: Self = Self(1);
    pub const REPLAY_POINTER: Self = Self(2);
    pub const ASYNC_KEYBOARD: Self = Self(3);
    pub const SYNC_KEYBOARD: Self = Self(4);
    pub const REPLAY_KEYBOARD: Self = Self(5);
    pub const ASYNC_BOTH: Self = Self(6);
    pub const SYNC_BOTH: Self = Self(7);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ClipOrdering(pub u8);
impl ClipOrdering {
    pub const UNSORTED: Self = Self(0);
    pub const Y_SORTED: Self = Self(1);
    pub const YX_SORTED: Self = Self(2);
    pub const YX_BANDED: Self = Self(3);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ColormapAlloc(pub u8);
impl ColormapAlloc {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self(1);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ImageFormat(pub u8);
impl ImageFormat {
    pub const XY_BITMAP: Self = Self(0);
    pub const XY_PIXMAP: Self = Self(1);
    pub const Z_PIXMAP: Self = Self(2);
}

impl From<ImageFormat> for u8 {
    #[inline]
    fn from(f: ImageFormat) -> Self {
        f.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct NotifyMode(pub u8);
impl NotifyMode {
    pub const NORMAL: Self = Self(0);
    pub const GRAB: Self = Self(1);
    pub const UNGRAB: Self = Self(2);
    pub const WHILE_GRABBED: Self = Self(3);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct NotifyDetail(pub u8);
impl NotifyDetail {
    pub const ANCESTOR: Self = Self(0);
    pub const VIRTUAL: Self = Self(1);
    pub const INFERIOR: Self = Self(2);
    pub const NONLINEAR: Self = Self(3);
    pub const NONLINEAR_VIRTUAL: Self = Self(4);
    pub const POINTER: Self = Self(5);
    pub const POINTER_ROOT: Self = Self(6);
    pub const NONE: Self = Self(7);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rectangle {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

/// Optional attributes for `CreateWindow` (packed in strict ascending CW bit order).
#[derive(Clone, Copy, Debug, Default)]
pub struct CreateWindowAux {
    pub background_pixmap: Option<u32>,
    pub background_pixel: Option<u32>,
    pub border_pixmap: Option<u32>,
    pub border_pixel: Option<u32>,
    pub bit_gravity: Option<u32>,
    pub win_gravity: Option<u32>,
    pub backing_store: Option<u32>,
    pub backing_planes: Option<u32>,
    pub backing_pixel: Option<u32>,
    pub override_redirect: Option<u32>,
    pub save_under: Option<u32>,
    pub event_mask: Option<EventMask>,
    pub do_not_propagate_mask: Option<EventMask>,
    pub colormap: Option<Colormap>,
    pub cursor: Option<Cursor>,
}

impl CreateWindowAux {
    #[inline]
    pub const fn new() -> Self {
        Self {
            background_pixmap: None,
            background_pixel: None,
            border_pixmap: None,
            border_pixel: None,
            bit_gravity: None,
            win_gravity: None,
            backing_store: None,
            backing_planes: None,
            backing_pixel: None,
            override_redirect: None,
            save_under: None,
            event_mask: None,
            do_not_propagate_mask: None,
            colormap: None,
            cursor: None,
        }
    }
    #[inline]
    pub const fn background_pixmap(mut self, v: u32) -> Self {
        self.background_pixmap = Some(v);
        self
    }
    #[inline]
    pub const fn background_pixel(mut self, v: u32) -> Self {
        self.background_pixel = Some(v);
        self
    }
    #[inline]
    pub const fn border_pixel(mut self, v: u32) -> Self {
        self.border_pixel = Some(v);
        self
    }
    #[inline]
    pub const fn override_redirect(mut self, v: u32) -> Self {
        self.override_redirect = Some(v);
        self
    }
    #[inline]
    pub const fn save_under(mut self, v: u32) -> Self {
        self.save_under = Some(v);
        self
    }
    #[inline]
    pub const fn event_mask(mut self, v: EventMask) -> Self {
        self.event_mask = Some(v);
        self
    }
    #[inline]
    pub const fn colormap(mut self, v: Colormap) -> Self {
        self.colormap = Some(v);
        self
    }
    #[inline]
    pub const fn cursor(mut self, v: Cursor) -> Self {
        self.cursor = Some(v);
        self
    }

    pub(crate) fn pack(&self) -> (u32, Vec<u32>) {
        let mut mask = 0u32;
        let mut vals = Vec::with_capacity(8);
        let fields: [(u32, Option<u32>); 15] = [
            (1 << 0, self.background_pixmap),
            (1 << 1, self.background_pixel),
            (1 << 2, self.border_pixmap),
            (1 << 3, self.border_pixel),
            (1 << 4, self.bit_gravity),
            (1 << 5, self.win_gravity),
            (1 << 6, self.backing_store),
            (1 << 7, self.backing_planes),
            (1 << 8, self.backing_pixel),
            (1 << 9, self.override_redirect),
            (1 << 10, self.save_under),
            (1 << 11, self.event_mask.map(EventMask::bits)),
            (1 << 12, self.do_not_propagate_mask.map(EventMask::bits)),
            (1 << 13, self.colormap),
            (1 << 14, self.cursor),
        ];
        for (bit, val) in fields {
            if let Some(v) = val {
                mask |= bit;
                vals.push(v);
            }
        }
        (mask, vals)
    }
}

/// Optional attributes for `ChangeWindowAttributes` (same CW bit layout as `CreateWindowAux`).
pub type ChangeWindowAttributesAux = CreateWindowAux;

/// Optional fields for `ConfigureWindow` (packed in strict ascending bit order).
#[derive(Clone, Copy, Debug, Default)]
pub struct ConfigureWindowAux {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub border_width: Option<u32>,
    pub sibling: Option<Window>,
    pub stack_mode: Option<StackMode>,
}

impl ConfigureWindowAux {
    #[inline]
    pub const fn new() -> Self {
        Self {
            x: None,
            y: None,
            width: None,
            height: None,
            border_width: None,
            sibling: None,
            stack_mode: None,
        }
    }
    #[inline]
    pub const fn x(mut self, v: i32) -> Self {
        self.x = Some(v);
        self
    }
    #[inline]
    pub const fn y(mut self, v: i32) -> Self {
        self.y = Some(v);
        self
    }
    #[inline]
    pub const fn width(mut self, v: u32) -> Self {
        self.width = Some(v);
        self
    }
    #[inline]
    pub const fn height(mut self, v: u32) -> Self {
        self.height = Some(v);
        self
    }
    #[inline]
    pub const fn border_width(mut self, v: u32) -> Self {
        self.border_width = Some(v);
        self
    }
    #[inline]
    pub const fn sibling(mut self, v: Window) -> Self {
        self.sibling = Some(v);
        self
    }
    #[inline]
    pub const fn stack_mode(mut self, v: StackMode) -> Self {
        self.stack_mode = Some(v);
        self
    }

    pub(crate) fn pack(&self) -> (u16, Vec<u32>) {
        let mut mask = 0u16;
        let mut vals = Vec::with_capacity(7);
        if let Some(v) = self.x {
            mask |= 1 << 0;
            vals.push(v as u32);
        }
        if let Some(v) = self.y {
            mask |= 1 << 1;
            vals.push(v as u32);
        }
        if let Some(v) = self.width {
            mask |= 1 << 2;
            vals.push(v);
        }
        if let Some(v) = self.height {
            mask |= 1 << 3;
            vals.push(v);
        }
        if let Some(v) = self.border_width {
            mask |= 1 << 4;
            vals.push(v);
        }
        if let Some(v) = self.sibling {
            mask |= 1 << 5;
            vals.push(v);
        }
        if let Some(v) = self.stack_mode {
            mask |= 1 << 6;
            vals.push(u32::from(v.0));
        }
        (mask, vals)
    }
}

/// Optional attributes for `CreateGC`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CreateGCAux {
    pub graphics_exposures: Option<u32>,
}

impl CreateGCAux {
    #[inline]
    pub const fn new() -> Self {
        Self { graphics_exposures: None }
    }

    #[inline]
    pub const fn graphics_exposures(mut self, v: u32) -> Self {
        self.graphics_exposures = Some(v);
        self
    }

    pub(crate) fn pack(&self) -> (u32, Vec<u32>) {
        let mut mask = 0u32;
        let mut vals = Vec::new();
        if let Some(v) = self.graphics_exposures {
            mask |= 1 << 16; // GC::GRAPHICS_EXPOSURES
            vals.push(v);
        }
        (mask, vals)
    }
}
