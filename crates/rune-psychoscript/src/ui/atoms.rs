//! `Atom` enum and compiled string-match dispatch for zero-lock `ui.*` prop decoding.

macro_rules! atoms {
    ($($atom:ident = $name:literal,)*) => {
        /// Standard `ui.*` prop names, by enum variant.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u16)]
        pub(crate) enum Atom { $($atom,)* }

        pub(crate) const NAMES: &[(&str, Atom)] = &[$(($name, Atom::$atom),)*];

        /// Maps a JS prop name directly to its [`Atom`] via compiled string matching
        /// (zero global lock, zero hashing).
        #[inline]
        pub(crate) fn atom(name: &str) -> Option<Atom> {
            match name {
                $($name => Some(Atom::$atom),)*
                _ => None,
            }
        }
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
