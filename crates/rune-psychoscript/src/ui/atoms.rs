//! `Atom` enum and compile-time direct-index LUT for zero-lock, O(1) `ui.*` prop decoding.

macro_rules! atoms {
    ($($atom:ident = $name:literal,)*) => {
        /// Standard `ui.*` prop names, by enum variant (`1 B`; `Option<Atom>` is also `1 B`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(u8)]
        pub(crate) enum Atom { $($atom,)* }

        pub(crate) const NAMES: &[(&str, Atom)] = &[$(($name, Atom::$atom),)*];
    };
}

atoms! {
    Key = "key", W = "w", H = "h", MinW = "minW", MinH = "minH", MaxW = "maxW", MaxH = "maxH",
    Grow = "grow", Shrink = "shrink", Pad = "pad", Px = "px", Py = "py", Pt = "pt", Pr = "pr",
    Pb = "pb", Pl = "pl", M = "m", Mx = "mx", My = "my", Mt = "mt", Mr = "mr", Mb = "mb", Ml = "ml",
    Opacity = "opacity", Role = "role", Label = "label", Help = "help", Gap = "gap",
    Align = "align", Justify = "justify", Center = "center", Wrap = "wrap", Fill = "fill",
    Hover = "hover", Press = "press", Border = "border", BorderWidth = "borderWidth",
    Radius = "radius", Clip = "clip", ScrollY = "scrollY", ScrollX = "scrollX",
    StickBottom = "stickBottom", OnPress = "onPress", MenuTrigger = "menuTrigger", Color = "color",
    Size = "size", Weight = "weight", LineHeight = "lineHeight", Tracking = "tracking",
    Mono = "mono", Tabular = "tabular", NoWrap = "noWrap", Truncate = "truncate",
    Selectable = "selectable", TextAlign = "textAlign", Count = "count",
    EstimatedRowHeight = "estimatedRowHeight", Version = "version", RenderRow = "renderRow",
    RowKey = "rowKey", RowVersions = "rowVersions", OnVisibleRows = "onVisibleRows",
    ScrollToIndex = "scrollToIndex", OnHover = "onHover", OnMiddlePress = "onMiddlePress",
    OnDrag = "onDrag", OnLink = "onLink", OnScroll = "onScroll",
    HoverTransition = "hoverTransition", HoverGroup = "hoverGroup",
    HoverGroupColor = "hoverGroupColor", RevealOnHover = "revealOnHover", Corners = "corners",
    Pin = "pin", Shadow = "shadow", Selected = "selected", Focusable = "focusable",
    Disabled = "disabled", HelpSide = "helpSide", HelpOpen = "helpOpen", FadeOut = "fadeOut",
    Dir = "dir", Cursor = "cursor", Hit = "hit", MaxLines = "maxLines", Matched = "matched",
    MatchedCrop = "matchedCrop", PressScale = "pressScale", Scale = "scale", Rotate = "rotate",
    Origin = "origin", Offset = "offset", Outline = "outline", OutlineWidth = "outlineWidth",
    Raise = "raise", Cols = "cols", Aspect = "aspect", Enter = "enter", Exit = "exit",
    Layout = "layout", DragAxis = "dragAxis", PressOffset = "pressOffset", Bounce = "bounce",
    Loop = "loop", Gradient = "gradient", Angle = "angle", Radial = "radial", Cx = "cx", Cy = "cy",
    Text = "text", Bold = "bold", Italic = "italic", Underline = "underline", Strike = "strike",
    Href = "href",
}

const _: () = assert!(NAMES.len() <= u8::MAX as usize);
const _: () = assert!(std::mem::size_of::<Atom>() == 1);
const _: () = assert!(std::mem::size_of::<Option<Atom>>() == 1);

impl Atom {
    /// Returns the static JS prop name for this [`Atom`].
    #[inline]
    pub(crate) const fn as_str(self) -> &'static str {
        NAMES[self as usize].0
    }

    /// Whether this [`Atom`] is valid only on `ui.rich` segment objects.
    #[inline]
    pub(crate) const fn is_rich_only(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Bold | Self::Italic | Self::Underline | Self::Strike | Self::Href
        )
    }
}

/// Compact prop key for custom `HostNode` entries: zero heap allocation for standard [`Atom`]
/// names and exact-fit `Box<str>` for custom host-defined prop names.
pub(crate) enum PropName {
    Atom(Atom),
    Custom(Box<str>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PropName>() == 16);

impl PropName {
    #[inline]
    pub(crate) fn from_entry(atom: Option<Atom>, name: &str) -> Self {
        match atom {
            Some(a) => Self::Atom(a),
            None => Self::Custom(Box::from(name)),
        }
    }

    #[inline]
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Atom(a) => a.as_str(),
            Self::Custom(s) => s,
        }
    }

    #[inline]
    pub(crate) fn atom(&self) -> Option<Atom> {
        match self {
            Self::Atom(a) => Some(*a),
            Self::Custom(_) => None,
        }
    }

    /// Owned Rust-heap bytes (`0` for standard [`Atom`] names, exact length for custom names).
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Atom(_) => 0,
            Self::Custom(s) => s.len(),
        }
    }
}

const TABLE_LEN: usize = 512;
const TABLE_MASK: usize = TABLE_LEN - 1;

#[inline]
const fn prop_slot(bytes: &[u8]) -> usize {
    let len = bytes.len();
    let b0 = bytes[0] as u32;
    let b1 = if len > 1 { bytes[1] as u32 } else { b0 };
    let b_last = bytes[len - 1] as u32;
    let b_prev = if len > 2 { bytes[len - 2] as u32 } else { b0 };
    let b_mid = bytes[len >> 1] as u32;
    let k1 = (len as u32) | (b0 << 8) | (b_last << 16) | (b_mid << 24);
    let k2 = b1 | (b_prev << 8);
    let h = (k1 ^ k2.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0x9e37_79b1);
    ((h >> 23) as usize) & TABLE_MASK
}

const fn max_atom_len() -> usize {
    let mut max = 0usize;
    let mut i = 0usize;
    while i < NAMES.len() {
        let len = NAMES[i].0.len();
        if len > max {
            max = len;
        }
        i += 1;
    }
    max
}

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0usize;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn build_atom_table() -> [Option<Atom>; TABLE_LEN] {
    assert!(
        NAMES.len() < TABLE_LEN / 2,
        "increase TABLE_LEN for Atom LUT"
    );
    let mut table: [Option<Atom>; TABLE_LEN] = [None; TABLE_LEN];
    let mut i = 0usize;
    while i < NAMES.len() {
        let (name, atom) = NAMES[i];
        let bytes = name.as_bytes();
        assert!(!bytes.is_empty(), "Atom name must not be empty");
        let mut idx = prop_slot(bytes);
        while let Some(existing) = table[idx] {
            assert!(
                !bytes_eq(existing.as_str().as_bytes(), bytes),
                "duplicate Atom prop name"
            );
            idx = (idx + 1) & TABLE_MASK;
        }
        table[idx] = Some(atom);
        i += 1;
    }
    table
}

const MAX_ATOM_LEN: usize = max_atom_len();
static ATOM_TABLE: [Option<Atom>; TABLE_LEN] = build_atom_table();

/// Maps a JS prop name to its [`Atom`] via a 512-byte compile-time direct-index LUT
/// (zero global lock, zero heap allocation, O(1) 5-byte signature + linear probe).
#[inline]
pub(crate) fn atom(name: &str) -> Option<Atom> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ATOM_LEN {
        return None;
    }
    let mut idx = prop_slot(bytes);
    while let Some(atom) = ATOM_TABLE[idx] {
        if atom.as_str() == name {
            return Some(atom);
        }
        idx = (idx + 1) & TABLE_MASK;
    }
    None
}

/// Every prop name the built-in nodes read.
pub fn prop_names() -> impl Iterator<Item = &'static str> {
    NAMES.iter().map(|(n, _)| *n)
}
