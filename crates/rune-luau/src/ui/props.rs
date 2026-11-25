//! `ui.*` props: names Luau interns as atoms, read straight off the stack and applied to an `El`.
//! A prop table is walked with `lua_rawiter`; each key's atom (a small integer Luau stores in the
//! string when it is interned) picks the setter, so a prop costs a switch, not a string compare.
//!
//! The names are layout (`w`, `pad`, `gap`, `align`), box (`fill`, `border`, `radius`,
//! `onPress`), text (`size`, `weight`, `color`) and list props (`count`, `renderRow`); colours are
//! palette names or `ui.hex(...)`.

#![allow(unsafe_code)]

use std::os::raw::{c_char, c_int};
use std::rc::Rc;

use mlua::ffi;
use rune::{Align, Color, El, ScrollSpec, TextStyle};

use super::effects::{self, Gradient};
use super::motion::{self, Presence};
use super::values::{Size, finite, non_neg, non_neg_int, numbers, parse_size, pos_int, positive, role, xy_pair};
pub(crate) use super::values::{Value, format_num, name, push_num, read};
use super::{Attach, Callback, Env};

macro_rules! atoms {
    ($($atom:ident = $name:literal,)*) => {
        /// Prop names, by atom.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        #[repr(i16)]
        pub(crate) enum Atom { $($atom,)* }

        const NAMES: &[(&str, Atom)] = &[$(($name, Atom::$atom),)*];

        fn by_name(bytes: &[u8]) -> Option<Atom> {
            match bytes {
                $(b if b == $name.as_bytes() => Some(Atom::$atom),)*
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
    OnHover = "onHover",
    OnMiddlePress = "onMiddlePress",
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
///
/// ```
/// assert!(rune_luau::prop_names().any(|name| name == "maxLines"));
/// ```
pub fn prop_names() -> impl Iterator<Item = &'static str> {
    NAMES.iter().map(|(n, _)| *n)
}

fn by_id(id: c_int) -> Option<Atom> {
    usize::try_from(id).ok().and_then(|i| NAMES.get(i)).map(|(_, a)| *a)
}

/// Luau's `useratom` callback: gives each prop name its atom when the string is first interned.
pub(crate) unsafe extern "C-unwind" fn useratom(_: *mut ffi::lua_State, s: *const c_char, len: usize) -> i16 {
    if len > 18 {
        return -1;
    }
    // SAFETY: Luau passes the new string's bytes and length.
    let bytes = unsafe { std::slice::from_raw_parts(s.cast::<u8>(), len) };
    by_name(bytes).map_or(-1, |a| a as i16)
}

/// The key at stack slot `idx` as an atom, or its text when it isn't a prop name.
pub(crate) unsafe fn key_atom<'a>(state: *mut ffi::lua_State, idx: c_int) -> Result<Atom, &'a str> {
    // SAFETY: the caller passes a valid slot; strings stay alive while their table is on the stack.
    unsafe {
        let (mut len, mut atom) = (0usize, -1);
        let p = ffi::lua_tolstringatom(state, idx, &mut len, &mut atom);
        if p.is_null() {
            return Err("(non-string key)");
        }
        if let Some(a) = by_id(atom) {
            return Ok(a);
        }
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), len);
        by_name(bytes).ok_or(std::str::from_utf8(bytes).unwrap_or("?"))
    }
}

/// `clip`: soft rectangular clip (`clip = true`) or rounded clip (`clip = radius`).
#[derive(Clone, Copy, Default)]
enum Clip {
    #[default]
    None,
    Soft,
    Rounded(f32),
}

/// Padding sides a prop set on its own (`pt`, `px`, ...), which `pad` leaves alone.
const TOP: u8 = 1;
const RIGHT: u8 = 2;
const BOTTOM: u8 = 4;
const LEFT: u8 = 8;

/// A node's props, read straight onto its element in the arena: most set it as they're read.
/// The rest wait here for the whole table, so the result doesn't depend on the order Luau walks
/// it: the press handler needs the key, `pad` yields to the sides set beside it, a text node's
/// style and colour land together, and `center`, `corners`, `selected` and `disabled` overrule
/// the props they overlap.
#[derive(Clone)]
pub(crate) struct Props {
    pub(crate) key: Option<String>,
    pub(crate) on_hover: Option<Rc<Callback>>,
    pub(crate) on_middle_press: Option<Rc<Callback>>,
    pub(crate) on_scroll: Option<Rc<Callback>>,
    pad: Option<f32>,
    sides: u8,
    role: Option<&'static str>,
    center: bool,
    corners: Option<[f32; 4]>,
    selected: bool,
    pub(crate) disabled: bool,
    /// `menuTrigger`: the `onPress` opens a menu, so a mouse runs it as its button goes down.
    menu_trigger: bool,
    text: TextStyle,
    color: Option<Color>,
    truncate: bool,
    fade_out: bool,
    single_line: bool,
    wrap: bool,
    max_lines: Option<usize>,
    matched_crop: bool,
    selectable: bool,
    text_align: Option<Align>,
    border: (Option<f32>, Option<Color>),
    outline: (Option<f32>, Option<Color>),
    raise: bool,
    clip: Clip,
    /// `gradient` with `angle`, `radial`, `cx` and `cy`, which may come in any order.
    gradient: Option<Box<Gradient>>,
    pub(crate) scroll: Option<(bool, bool)>,
    stick_bottom: bool,
    /// `enter`, `exit` and `layout`, dropped under reduced motion except an `enter` or `exit` of `none`.
    enter: Option<Presence>,
    exit: Option<Presence>,
    layout: bool,
    /// A prop whose effect depends on more than its value and the colours (`shadow`): the node
    /// can't be a template.
    pub(crate) uncacheable: bool,
}

impl Props {
    /// A node's props before any are read: text starts from the host's text style.
    pub(crate) fn new(env: &Env) -> Self {
        Props {
            key: None,
            on_hover: None,
            on_middle_press: None,
            on_scroll: None,
            pad: None,
            sides: 0,
            role: None,
            center: false,
            corners: None,
            selected: false,
            disabled: false,
            menu_trigger: false,
            text: env.text,
            color: None,
            truncate: false,
            fade_out: false,
            single_line: false,
            wrap: false,
            max_lines: None,
            matched_crop: false,
            selectable: false,
            text_align: None,
            border: (None, None),
            outline: (None, None),
            raise: false,
            clip: Clip::None,
            gradient: None,
            scroll: None,
            stick_bottom: false,
            enter: None,
            exit: None,
            layout: false,
            uncacheable: false,
        }
    }

    /// Applies what waited for the whole table: the press, middle-click, hover and scroll handlers
    /// (`press` is the node's `onPress`), then the props that depend on others, the text style and
    /// the key.
    pub(crate) fn finish(self, e: &mut El, env: &Env, is_text: bool, press: Option<Rc<Callback>>, attach: &'static Attach) {
        let press = press.filter(|_| !self.disabled);
        let middle = self.on_middle_press.filter(|_| !self.disabled);
        let key: Option<Rc<str>> = (press.is_some() || middle.is_some() || self.on_hover.is_some() || self.on_scroll.is_some()).then(|| self.key.as_deref().map(Into::into)).flatten();
        if let Some(cb) = press {
            (attach.press)(e, cb, key.clone(), Rc::new([]));
            // Kobalte's `Menu.Trigger` opens on a mouse's `pointerdown`; keys and taps on the click.
            if self.menu_trigger {
                with(e, El::press_on_down);
            }
        }
        if let Some(cb) = middle {
            with(e, |e| (attach.middle)(e, cb, key.clone()));
        }
        if let Some(cb) = self.on_hover {
            with(e, |e| (attach.hover)(e, cb, key.clone()));
        }
        match (self.pad, self.sides) {
            (Some(p), 0) => _ = e.set_padding(p),
            (Some(p), s) => {
                if s & TOP == 0 {
                    e.set_pt(p);
                }
                if s & RIGHT == 0 {
                    e.set_pr(p);
                }
                if s & BOTTOM == 0 {
                    e.set_pb(p);
                }
                if s & LEFT == 0 {
                    e.set_pl(p);
                }
            }
            (None, _) => {}
        }
        if let Some(r) = self.role {
            e.set_role(r);
        }
        if self.center {
            e.set_center();
        }
        if let Some(r) = self.corners {
            with(e, |e| e.corners(r));
        }
        if self.selected {
            if let Some(c) = env.color("selected") {
                e.set_fill(c);
            }
            with(e, |e| e.focus_selected(true));
        }
        if self.disabled {
            with(e, |e| e.disabled(true));
        }
        if is_text {
            e.set_font(self.text).set_color(self.color.unwrap_or_else(|| env.text_color()));
            if self.truncate {
                e.set_truncate();
            }
            if self.fade_out {
                with(e, El::truncate_fade);
            }
            if self.single_line {
                with(e, El::single_line);
            }
            if self.wrap {
                e.set_wrap();
            }
            if let Some(lines) = self.max_lines {
                with(e, |e| e.max_lines(lines));
            }
            if self.selectable {
                e.set_selectable(true);
            }
            if let Some(a) = self.text_align {
                e.set_align(a);
            }
        } else if let Some(c) = self.color {
            e.set_color(c);
        }
        if self.matched_crop {
            with(e, El::matched_crop);
        }
        if self.border != (None, None) {
            let c = self.border.1.unwrap_or_else(|| env.color("separator").unwrap_or(Color::TRANSPARENT));
            e.set_border(self.border.0.unwrap_or(1.0), c);
        }
        if self.outline != (None, None) {
            let c = self.outline.1.unwrap_or_else(|| env.color("separator").unwrap_or(Color::TRANSPARENT));
            with(e, |e| e.outline(self.outline.0.unwrap_or(1.0), 0.0, c));
        }
        if self.raise {
            with(e, El::raise);
        }
        with(e, |e| motion::apply(e, self.enter, self.exit, env.reduced_motion));
        if self.layout && !env.reduced_motion {
            with(e, El::animate_layout);
        }
        if let Some(g) = self.gradient {
            with(e, |e| g.apply(e));
        }
        match self.clip {
            Clip::None => {}
            Clip::Soft => _ = e.set_clip_soft(0.0),
            Clip::Rounded(r) => with(e, |e| e.clip_rounded(r)),
        }
        match self.scroll {
            Some((true, true)) => e.set_scroll_xy(),
            Some((true, false)) => e.set_scroll_x(),
            Some((false, _)) => e.set_scroll(ScrollSpec { stick_bottom: self.stick_bottom }),
            None => e,
        };
        if let Some(cb) = self.on_scroll
            && self.scroll.is_some()
        {
            with(e, |e| (attach.scroll)(e, cb, key));
        }
        if let Some(k) = self.key {
            e.set_key(k);
        }
    }

    /// Decodes one prop onto `e`, or keeps it for `finish`, or says what was wrong with its
    /// value.
    pub(crate) fn decode(&mut self, e: &mut El, atom: Atom, v: Value<'_>, env: &Env, is_text: bool) -> Result<(), String> {
        let name = NAMES[atom as usize].0;
        let num = |v: Value<'_>| match v {
            Value::Num(n) => Ok(n as f32),
            other => Err(format!("{name} must be a number, got {}", self::name(other))),
        };
        let flag = |v: Value<'_>| match v {
            Value::Bool(b) => Ok(b),
            Value::Nil => Ok(false),
            other => Err(format!("{name} must be a boolean, got {}", self::name(other))),
        };
        let color = |v: Value<'_>| match v {
            Value::Str(s) => env.resolve(s),
            other => Err(format!("{name} must be a color token or ui.hex(...), got {}", self::name(other))),
        };
        let string = |v| as_str(atom, v);
        match atom {
            Atom::Key => {
                self.key = Some(match v {
                    Value::Num(n) => format_num(n),
                    v => string(v)?.to_owned(),
                })
            }
            Atom::W => {
                match parse_size(name, v)? {
                    Size::Points(n) => e.set_w(n),
                    Size::Full => e.set_w_full(),
                    Size::Frac(f) => e.set_w_frac(f),
                };
            }
            Atom::H => {
                match parse_size(name, v)? {
                    Size::Points(n) => e.set_h(n),
                    Size::Full => e.set_h_full(),
                    Size::Frac(f) => e.set_h_frac(f),
                };
            }
            Atom::MinW => _ = e.set_min_w(num(v)?),
            Atom::MaxW => _ = e.set_max_w(num(v)?),
            Atom::MinH => _ = e.set_min_h(num(v)?),
            Atom::MaxH => _ = e.set_max_h(num(v)?),
            Atom::Grow => _ = e.set_grow(num(v)?),
            Atom::Shrink => {
                if flag(v)? {
                    e.set_shrink();
                }
            }
            Atom::Pad => self.pad = Some(num(v)?),
            Atom::Px => {
                let n = num(v)?;
                e.set_pl(n).set_pr(n);
                self.sides |= LEFT | RIGHT;
            }
            Atom::Py => {
                let n = num(v)?;
                e.set_pt(n).set_pb(n);
                self.sides |= TOP | BOTTOM;
            }
            Atom::Pt => {
                e.set_pt(num(v)?);
                self.sides |= TOP;
            }
            Atom::Pr => {
                e.set_pr(num(v)?);
                self.sides |= RIGHT;
            }
            Atom::Pb => {
                e.set_pb(num(v)?);
                self.sides |= BOTTOM;
            }
            Atom::Pl => {
                e.set_pl(num(v)?);
                self.sides |= LEFT;
            }
            Atom::M => {
                let n = num(v)?;
                e.set_mt(n).set_mr(n).set_mb(n).set_ml(n);
            }
            Atom::Mx => {
                let n = num(v)?;
                e.set_ml(n).set_mr(n);
            }
            Atom::My => {
                let n = num(v)?;
                e.set_mt(n).set_mb(n);
            }
            Atom::Mt => _ = e.set_mt(num(v)?),
            Atom::Mr => _ = e.set_mr(num(v)?),
            Atom::Mb => _ = e.set_mb(num(v)?),
            Atom::Ml => _ = e.set_ml(num(v)?),
            Atom::Opacity => _ = e.set_opacity(num(v)?),
            Atom::Role => {
                let s = string(v)?;
                self.role = Some(role(s).ok_or_else(|| format!("unknown role {s}"))?);
            }
            Atom::Label => _ = e.set_label(string(v)?),
            Atom::Help => _ = e.set_help(string(v)?),
            Atom::Gap => _ = e.set_gap(num(v)?),
            Atom::Align => {
                match v {
                    Value::Str("start") => e.set_items_start(),
                    Value::Str("center") => e.set_items_center(),
                    Value::Str("end") => e.set_items_end(),
                    Value::Str("stretch") => e.set_items_stretch(),
                    other => return Err(format!("align must be start, center, end or stretch, got {}", self::name(other))),
                };
            }
            Atom::Justify => {
                match v {
                    Value::Str("start") => e.set_justify_start(),
                    Value::Str("center") => e.set_justify_center(),
                    Value::Str("end") => e.set_justify_end(),
                    Value::Str("between") => e.set_justify_between(),
                    other => return Err(format!("justify must be start, center, end or between, got {}", self::name(other))),
                };
            }
            Atom::Center => self.center = flag(v)?,
            Atom::Wrap if is_text => self.wrap = flag(v)?,
            Atom::Wrap => {
                if flag(v)? {
                    e.set_flex_wrap();
                }
            }
            Atom::Fill => _ = e.set_fill(color(v)?),
            Atom::Hover => _ = e.set_hover(color(v)?),
            Atom::Press => _ = e.set_press(color(v)?),
            Atom::Border => self.border.1 = Some(color(v)?),
            Atom::BorderWidth => self.border.0 = Some(num(v)?),
            Atom::Radius => _ = e.set_radius(num(v)?),
            Atom::Clip => {
                self.clip = match v {
                    Value::Bool(true) => Clip::Soft,
                    Value::Bool(false) | Value::Nil => Clip::None,
                    Value::Num(n) if n.is_finite() && n >= 0.0 => Clip::Rounded(n as f32),
                    Value::Num(n) => return Err(format!("clip radius must be a non-negative finite number, got {n}")),
                    other => return Err(format!("clip must be a boolean or number, got {}", self::name(other))),
                };
            }
            Atom::ScrollY | Atom::ScrollX => {
                if flag(v)? {
                    let (x, y) = self.scroll.unwrap_or((false, false));
                    self.scroll = Some(if atom == Atom::ScrollX { (true, y) } else { (x, true) });
                }
            }
            Atom::StickBottom => self.stick_bottom = flag(v)?,
            Atom::Color => self.color = Some(color(v)?),
            Atom::Size => self.text.size = num(v)?,
            Atom::Weight => {
                self.text.weight = match v {
                    Value::Str("regular") => env.weights[0],
                    Value::Str("medium") => env.weights[1],
                    Value::Str("semibold") => env.weights[2],
                    Value::Str("bold") => env.weights[3],
                    Value::Num(n) => n as f32,
                    other => return Err(format!("weight must be regular, medium, semibold or bold, got {}", self::name(other))),
                }
            }
            Atom::HoverTransition => match v {
                Value::Str("instant") => with(e, |e| e.hover_motion(rune::Anim::INSTANT, rune::Anim::INSTANT)),
                Value::Str("default") | Value::Nil => {}
                Value::Num(n) => {
                    let anim = effects::hover_seconds(n)?;
                    with(e, |e| e.hover_motion(anim, anim));
                }
                other => return Err(format!("hoverTransition must be default, instant or seconds, got {}", self::name(other))),
            },
            Atom::HoverGroup => {
                if flag(v)? {
                    with(e, El::hover_group);
                }
            }
            Atom::HoverGroupColor => {
                let c = color(v)?;
                with(e, |e| e.group_color(c));
            }
            Atom::RevealOnHover => {
                if flag(v)? {
                    with(e, |e| e.group_opacity(0.0, 1.0));
                }
            }
            Atom::Shadow => match v {
                Value::Str(s) => {
                    self.uncacheable = true;
                    if let Some(shadows) = env.shadows.as_ref().and_then(|f| f(s, env.dark)) {
                        // In CSS order, the first on top.
                        with(e, |e| shadows.into_iter().rev().fold(e, El::box_shadow));
                    }
                }
                Value::Nil => {}
                other => return Err(format!("shadow must be an elevation name, got {}", self::name(other))),
            },
            Atom::Selected => self.selected = flag(v)?,
            Atom::Focusable => {
                if flag(v)? {
                    with(e, |e| e.focusable(true));
                }
            }
            Atom::Disabled => self.disabled = flag(v)?,
            Atom::MenuTrigger => self.menu_trigger = flag(v)?,
            Atom::HelpSide => {
                let side = match v {
                    Value::Str("top") => Some(rune::Side::Top),
                    Value::Str("left") => Some(rune::Side::Left),
                    Value::Str("right") => Some(rune::Side::Right),
                    _ => None,
                };
                if let Some(side) = side {
                    with(e, |e| e.help_side(side));
                }
            }
            // A Copy button's "Copied" held up after the press (`El::help_open`).
            Atom::HelpOpen => {
                if flag(v)? {
                    with(e, |e| e.help_open(true));
                }
            }
            Atom::FadeOut => self.fade_out = flag(v)?,
            // HTML's `dir`: `ltr` or `rtl` lays the subtree out that way whatever the window's
            // direction, `auto` takes a text's first strong direction.
            Atom::Dir => {
                let dir = match string(v)? {
                    "ltr" => rune::Direction::Ltr,
                    "rtl" => rune::Direction::Rtl,
                    "auto" => rune::Direction::Auto,
                    s => return Err(format!("unknown dir {s}")),
                };
                with(e, |e| e.dir(dir));
            }
            // CSS `cursor`, by its CSS name: the pointer's shape over the node and over what is
            // inside it that sets none.
            Atom::Cursor => {
                let cursor = match string(v)? {
                    "default" => rune::Cursor::Default,
                    "pointer" => rune::Cursor::Pointer,
                    "text" => rune::Cursor::Text,
                    "grab" => rune::Cursor::Grab,
                    "grabbing" => rune::Cursor::Grabbing,
                    "not-allowed" => rune::Cursor::NotAllowed,
                    "move" => rune::Cursor::Move,
                    "all-scroll" => rune::Cursor::AllScroll,
                    "col-resize" => rune::Cursor::ResizeColumn,
                    "row-resize" => rune::Cursor::ResizeRow,
                    "ew-resize" => rune::Cursor::ResizeEw,
                    "ns-resize" => rune::Cursor::ResizeNs,
                    "nwse-resize" => rune::Cursor::ResizeNwse,
                    "nesw-resize" => rune::Cursor::ResizeNesw,
                    "n-resize" => rune::Cursor::ResizeN,
                    "e-resize" => rune::Cursor::ResizeE,
                    "s-resize" => rune::Cursor::ResizeS,
                    "w-resize" => rune::Cursor::ResizeW,
                    "alias" => rune::Cursor::Alias,
                    "copy" => rune::Cursor::Copy,
                    "crosshair" => rune::Cursor::Crosshair,
                    "cell" => rune::Cursor::Cell,
                    "zoom-in" => rune::Cursor::ZoomIn,
                    "zoom-out" => rune::Cursor::ZoomOut,
                    "wait" => rune::Cursor::Wait,
                    s => return Err(format!("unknown cursor {s}")),
                };
                with(e, |e| e.cursor(cursor));
            }
            Atom::MaxLines => self.max_lines = Some(non_neg_int(name, v)?),
            Atom::Matched => {
                let s = string(v)?;
                if s.is_empty() {
                    return Err("matched must be a non-empty string".into());
                }
                with(e, |e| e.matched(s));
            }
            Atom::MatchedCrop => self.matched_crop = flag(v)?,
            Atom::PressScale => {
                let n = positive(name, v)?;
                with(e, |e| e.press_scale(n));
            }
            Atom::Scale => {
                let n = non_neg(name, v)?;
                with(e, |e| e.scale(n));
            }
            Atom::Rotate => {
                let deg = finite(name, v)?;
                with(e, |e| e.rotate(deg.to_radians()));
            }
            Atom::Outline => self.outline.1 = Some(color(v)?),
            Atom::OutlineWidth => self.outline.0 = Some(non_neg(name, v)?),
            Atom::Raise => self.raise = flag(v)?,
            Atom::Cols => {
                let n = pos_int(name, v)?;
                with(e, |e| e.equal_columns(n));
            }
            Atom::Aspect => _ = e.set_aspect_ratio(positive(name, v)?),
            Atom::Enter | Atom::Exit => {
                let side = match v {
                    Value::Nil => None,
                    v => Some(motion::parse(string(v)?, atom == Atom::Exit)?),
                };
                if atom == Atom::Exit {
                    self.exit = side;
                } else {
                    self.enter = side;
                }
            }
            Atom::Layout => self.layout = flag(v)?,
            Atom::DragAxis => match v {
                Value::Str("x") => with(e, |e| e.touch_drag_axis(true)),
                Value::Str("y") => with(e, |e| e.touch_drag_axis(false)),
                Value::Nil => {}
                Value::Str(s) => return Err(format!("dragAxis must be \"x\" or \"y\", got {s:?}")),
                other => return Err(format!("dragAxis must be \"x\" or \"y\", got {}", self::name(other))),
            },
            Atom::Bounce => {
                if let Some(spring) = effects::bounce(v)? {
                    with(e, |e| e.scale_motion(spring));
                }
            }
            Atom::Loop => match v {
                Value::Str(s) => {
                    let spec = effects::parse_loop(s)?;
                    with(e, |e| e.looping(spec));
                }
                Value::Nil => {}
                other => return Err(format!("loop must be a string, got {}", self::name(other))),
            },
            Atom::Angle => self.gradient.get_or_insert_default().set_angle(finite(name, v)?),
            Atom::Radial => self.gradient.get_or_insert_default().set_radial(positive(name, v)?),
            Atom::Cx => self.gradient.get_or_insert_default().set_cx(finite(name, v)?),
            Atom::Cy => self.gradient.get_or_insert_default().set_cy(finite(name, v)?),
            // Tables, read off the stack by `decode_at`.
            Atom::Corners | Atom::Pin | Atom::Origin | Atom::Offset | Atom::PressOffset | Atom::Gradient => return Err(format!("{name} must be a table, got {}", self::name(v))),
            Atom::LineHeight => self.text = self.text.lh(num(v)?),
            Atom::Tracking => self.text = self.text.tracking(num(v)?),
            Atom::Mono => {
                if flag(v)? {
                    self.text = self.text.mono();
                }
            }
            Atom::Tabular => {
                if flag(v)? {
                    self.text = self.text.features("'tnum' 1");
                }
            }
            Atom::NoWrap => {
                if flag(v)? {
                    self.wrap = false;
                    self.single_line = true;
                }
            }
            Atom::Truncate => self.truncate = flag(v)?,
            Atom::Selectable => self.selectable = flag(v)?,
            Atom::TextAlign => {
                self.text_align = Some(match v {
                    Value::Str("start") => Align::Start,
                    Value::Str("center") => Align::Center,
                    Value::Str("end") => Align::End,
                    other => return Err(format!("textAlign must be start, center or end, got {}", self::name(other))),
                })
            }
            // Read by the node that takes them; elsewhere they mean nothing.
            Atom::OnPress | Atom::OnHover | Atom::OnMiddlePress | Atom::OnScroll | Atom::Count | Atom::EstimatedRowHeight | Atom::Version | Atom::RenderRow | Atom::RowKey | Atom::RowVersions | Atom::OnVisibleRows => {
                super::unknown_prop(env, None, name)?;
            }
        }
        Ok(())
    }

    /// Decodes the prop whose value is at stack slot `idx` onto `e`, reading the table-valued
    /// ones (`corners`, `pin`, `origin`, `offset`, `pressOffset`, `gradient`) off the stack.
    pub(crate) unsafe fn decode_at(&mut self, e: &mut El, state: *mut ffi::lua_State, atom: Atom, idx: c_int, env: &Env, is_text: bool) -> Result<(), String> {
        // SAFETY: the caller passes a valid slot.
        let v = unsafe { read(state, idx) };
        match (atom, v) {
            (Atom::Corners | Atom::Pin | Atom::Origin | Atom::Offset | Atom::PressOffset | Atom::Gradient, Value::Nil) => Ok(()),
            (Atom::Corners, Value::Other("table")) => {
                // SAFETY: slot `idx` holds a table.
                let r = unsafe { numbers::<4>(state, idx, &[]) };
                self.corners = Some(r.map(|n| n.unwrap_or(0.0)));
                Ok(())
            }
            (Atom::Pin, Value::Other("table")) => {
                // SAFETY: slot `idx` holds a table.
                let [l, t, r, b] = unsafe { numbers::<4>(state, idx, &["left", "top", "right", "bottom"]) };
                e.set_pin(l, t, r, b);
                Ok(())
            }
            (Atom::Origin, Value::Other("table")) => {
                // SAFETY: slot `idx` holds a table.
                let [x, y] = unsafe { xy_pair(state, idx, "origin", [0.5, 0.5]) }?;
                with(e, |e| e.origin(x, y));
                Ok(())
            }
            (Atom::Offset, Value::Other("table")) => {
                // SAFETY: slot `idx` holds a table.
                let [x, y] = unsafe { xy_pair(state, idx, "offset", [0.0, 0.0]) }?;
                with(e, |e| e.offset(x, y));
                Ok(())
            }
            (Atom::PressOffset, Value::Other("table")) => {
                // SAFETY: slot `idx` holds a table.
                let [x, y] = unsafe { xy_pair(state, idx, "pressOffset", [0.0, 0.0]) }?;
                with(e, |e| e.press_offset(x, y));
                Ok(())
            }
            (Atom::Gradient, Value::Other("table")) => {
                // SAFETY: slot `idx` holds a table.
                unsafe { self.gradient.get_or_insert_default().read_colors(state, idx, env) }
            }
            _ => self.decode(e, atom, v, env, is_text),
        }
    }

}

/// Runs a by-value builder on `e` in place, for the props Rune has no in-place setter for.
fn with(e: &mut El, f: impl FnOnce(El) -> El) {
    let taken = std::mem::replace(e, rune::el());
    *e = f(taken);
}

fn as_str(atom: Atom, v: Value<'_>) -> Result<&str, String> {
    match v {
        Value::Str(s) => Ok(s),
        other => Err(format!("{} must be a string, got {}", NAMES[atom as usize].0, name(other))),
    }
}

#[cfg(test)]
#[path = "props_tests.rs"]
mod tests;
