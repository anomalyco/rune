//! Pre-interned JS property keys and `Atom` enum for zero-string-comparison `ui.*` prop decoding.

use crate::bridge::{HostCtx, Key};
use rustc_hash::FxHashMap;

macro_rules! atoms {
    ($($atom:ident = $name:literal,)*) => {
        /// Standard `ui.*` prop names, by enum variant.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u16)]
        pub(crate) enum Atom { $($atom,)* }

        pub(crate) const NAMES: &[(&str, Atom)] = &[$(($name, Atom::$atom),)*];
    };
}

atoms! {
    Key = "key",
    W = "w",
    H = "h",
    MinW = "minW",
    MinH = "minH",
    MaxW = "maxW",
    MaxH = "maxH",
    Grow = "grow",
    Shrink = "shrink",
    Pad = "pad",
    Px = "px",
    Py = "py",
    Pt = "pt",
    Pr = "pr",
    Pb = "pb",
    Pl = "pl",
    M = "m",
    Mx = "mx",
    My = "my",
    Mt = "mt",
    Mr = "mr",
    Mb = "mb",
    Ml = "ml",
    Opacity = "opacity",
    Role = "role",
    Label = "label",
    Help = "help",
    Gap = "gap",
    Align = "align",
    Justify = "justify",
    Center = "center",
    Wrap = "wrap",
    Fill = "fill",
    Hover = "hover",
    Press = "press",
    Border = "border",
    BorderWidth = "borderWidth",
    Radius = "radius",
    Clip = "clip",
    ScrollY = "scrollY",
    ScrollX = "scrollX",
    StickBottom = "stickBottom",
    OnPress = "onPress",
    MenuTrigger = "menuTrigger",
    Color = "color",
    Size = "size",
    Weight = "weight",
    LineHeight = "lineHeight",
    Tracking = "tracking",
    Mono = "mono",
    Tabular = "tabular",
    NoWrap = "noWrap",
    Truncate = "truncate",
    Selectable = "selectable",
    TextAlign = "textAlign",
    Count = "count",
    EstimatedRowHeight = "estimatedRowHeight",
    Version = "version",
    RenderRow = "renderRow",
    RowKey = "rowKey",
    RowVersions = "rowVersions",
    OnVisibleRows = "onVisibleRows",
    ScrollToIndex = "scrollToIndex",
    OnHover = "onHover",
    OnMiddlePress = "onMiddlePress",
    OnDrag = "onDrag",
    OnLink = "onLink",
    OnScroll = "onScroll",
    HoverTransition = "hoverTransition",
    HoverGroup = "hoverGroup",
    HoverGroupColor = "hoverGroupColor",
    RevealOnHover = "revealOnHover",
    Corners = "corners",
    Pin = "pin",
    Shadow = "shadow",
    Selected = "selected",
    Focusable = "focusable",
    Disabled = "disabled",
    HelpSide = "helpSide",
    HelpOpen = "helpOpen",
    FadeOut = "fadeOut",
    Dir = "dir",
    Cursor = "cursor",
    MaxLines = "maxLines",
    Matched = "matched",
    MatchedCrop = "matchedCrop",
    PressScale = "pressScale",
    Scale = "scale",
    Rotate = "rotate",
    Origin = "origin",
    Offset = "offset",
    Outline = "outline",
    OutlineWidth = "outlineWidth",
    Raise = "raise",
    Cols = "cols",
    Aspect = "aspect",
    Enter = "enter",
    Exit = "exit",
    Layout = "layout",
    DragAxis = "dragAxis",
    PressOffset = "pressOffset",
    Bounce = "bounce",
    Loop = "loop",
    Gradient = "gradient",
    Angle = "angle",
    Radial = "radial",
    Cx = "cx",
    Cy = "cy",
}

/// Every prop name the built-in nodes read.
pub fn prop_names() -> impl Iterator<Item = &'static str> {
    NAMES.iter().map(|(n, _)| *n)
}

/// Pre-interned [`Key`] table for one VM: maps every standard prop key to its [`Atom`] and caches
/// hot field keys (events, geometry, view properties, element handles).
pub(crate) struct PropKeys {
    atoms: FxHashMap<Key, Atom>,
    pub(crate) el_handle: Key,
    pub(crate) pin_sides: [Key; 4],
    pub(crate) xy: [Key; 2],
    pub(crate) dark: Key,
    pub(crate) reduced_motion: Key,
    pub(crate) kind: Key,
    pub(crate) key: Key,
    pub(crate) shift: Key,
    pub(crate) alt: Key,
    pub(crate) mod_key: Key,
    pub(crate) first: Key,
    pub(crate) last: Key,
    pub(crate) entered: Key,
    pub(crate) max_x: Key,
    pub(crate) max_y: Key,
    pub(crate) fx: Key,
    pub(crate) fy: Key,
    pub(crate) dx: Key,
    pub(crate) dy: Key,
    pub(crate) phase: Key,
    pub(crate) cancelled: Key,
    pub(crate) href: Key,
}

impl PropKeys {
    pub(crate) fn new(ctx: &mut HostCtx<'_>) -> Self {
        let mut atoms = FxHashMap::with_capacity_and_hasher(NAMES.len(), Default::default());
        for &(name, atom) in NAMES {
            atoms.insert(ctx.key(name), atom);
        }
        PropKeys {
            atoms,
            el_handle: ctx.key("__rune_el"),
            pin_sides: [
                ctx.key("left"),
                ctx.key("top"),
                ctx.key("right"),
                ctx.key("bottom"),
            ],
            xy: [ctx.key("x"), ctx.key("y")],
            dark: ctx.key("dark"),
            reduced_motion: ctx.key("reducedMotion"),
            kind: ctx.key("kind"),
            key: ctx.key("key"),
            shift: ctx.key("shift"),
            alt: ctx.key("alt"),
            mod_key: ctx.key("mod"),
            first: ctx.key("first"),
            last: ctx.key("last"),
            entered: ctx.key("entered"),
            max_x: ctx.key("maxX"),
            max_y: ctx.key("maxY"),
            fx: ctx.key("fx"),
            fy: ctx.key("fy"),
            dx: ctx.key("dx"),
            dy: ctx.key("dy"),
            phase: ctx.key("phase"),
            cancelled: ctx.key("cancelled"),
            href: ctx.key("href"),
        }
    }

    #[inline(always)]
    pub(crate) fn atom(&self, key: Key) -> Option<Atom> {
        self.atoms.get(&key).copied()
    }
}
