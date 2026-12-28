//! Layout direction: `El::dir` lays a subtree out right to left (or left to right inside one
//! that is), as HTML's `dir` attribute does, and `El::mirror_in_rtl` flips a directional icon.
//!
//! Layout runs left to right; a right-to-left element then mirrors where its children sit inside
//! it, so a row's first child is at its right, start and end alignment swap, and an absolute
//! child's left inset is its right. Its own padding, border sides, corner radii, soft clip
//! edges and linear gradients swap left and right with it, as CSS's logical `start` and `end`
//! resolve: in this model `left` means start (`El::unmirrored` keeps an element physical).
//! An `El::anchored` overlay's `Left` and `Right` sides and a `Top` or `Bottom` overlay's
//! `Start` and `End` alignment swap too, and horizontal shadow offsets (`Shadow.x`, including
//! `El::stuck_shadow`) negate unless `El::unmirrored` keeps them physical. `El::offset` and
//! other visual transforms stay physical, as CSS's do. Text lays out with a right-to-left
//! paragraph
//! direction (bidi base level), so its `Start` alignment is its right edge.
//!
//! Each element's direction resolves as one step down the tree ([`step`]), from its parent's
//! [`Flow`] and its own [`DirEvent`]. Nothing is mirrored in a window that sets no
//! right-to-left direction: layout reads one small enum per element.
use super::*;

pub use rune_text_types::Direction;
#[doc(hidden)] pub use rune_text_types::Flow;
use rune_text_types::first_strong_char;

impl El {
    /// Lays this element and its subtree out in `dir` (see [`Direction`]): `Rtl` mirrors rows,
    /// start and end alignment, padding, border sides, corner radii, anchored overlays and
    /// horizontal scrolling, and gives text a right-to-left paragraph direction; `Ltr` inside a
    /// right-to-left subtree keeps an island in its own order (a path, a command, code), and
    /// `Auto` takes the direction of the text it holds (a title, a name, a message). Elements
    /// that set none take their parent's; the window's root runs left to right.
    pub fn dir(mut self, dir: Direction) -> Self {
        self.flags.set_dir(dir);
        self
    }

    /// Draws this [`text`](crate::text()), [`rich`], or
    /// [`text_input`] strictly left-to-right in logical byte order when
    /// `enabled` is true, bypassing UAX #9 bidirectional reordering so RTL scripts and explicit
    /// bidi controls (such as U+202E RIGHT-TO-LEFT OVERRIDE) never reverse visual order.
    ///
    /// Caret movement, selection, and hit-testing follow the same strict logical left-to-right
    /// order. Intended for code, hex, protocol, and security-sensitive editors/viewers.
    pub fn text_byte_order(mut self, enabled: bool) -> Self {
        if let Some(inp) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            inp.edit.set_byte_order(enabled);
            inp.byte_order_override = Some(enabled);
        }
        if let Some(t) = &mut self.text {
            let next = if enabled {
                TextDir::ByteOrder
            } else if t.dir() == TextDir::ByteOrder {
                TextDir::Auto
            } else {
                t.dir()
            };
            if t.dir() != next {
                t.set_dir(next);
                t.clear_shape();
            }
        }
        self
    }

    /// Keeps this element where left-to-right layout puts it inside a right-to-left parent,
    /// unmirrored, as a CSS physical `left` or `right` inset stays put under `dir="rtl"`: room
    /// kept clear of the window's own controls (Windows' caption buttons stay on the right,
    /// macOS's traffic lights on the left), or a pin that must not swap sides. Its own subtree
    /// still lays out in its direction.
    pub fn unmirrored(mut self) -> Self {
        self.cold_mut().unmirrored = true;
        self
    }

    /// Flips this element's icon left to right when it lays out right to left, for an icon
    /// that points along the line (a chevron, an arrow, a back button), as `@opencode/ui`'s
    /// `data-directional` icons do. Icons that don't point keep their drawing. A turned element
    /// or icon (`El::rotate`, `El::icon_rotation`) turns the other way, as a CSS `scaleX(-1)`
    /// outside its rotation: a collapsed disclosure's chevron turned to point right points left.
    /// Diagonal resize cursors (`Cursor::ResizeNwse` and `Cursor::ResizeNesw`) swap in kind,
    /// and horizontal `LoopSpec::slide` offsets reverse along X in right-to-left flow.
    pub fn mirror_in_rtl(mut self) -> Self {
        self.vis.cold_mut().mirror_rtl = true;
        self
    }

    /// Sets the content language of this element and its descendants to a canonical BCP 47 tag
    /// (such as `"ja"`, `"zh-Hant"`, or `"fr"`), overriding script-based CJK fallback guessing
    /// and exposing it to assistive technologies and the web DOM mirror.
    ///
    /// Passing an empty or whitespace-only string explicitly clears any inherited `El::lang` for
    /// this subtree, returning to the app's interface language and default detection. Malformed
    /// non-empty tags are ignored without allocating cold element storage.
    pub fn lang(mut self, tag: impl AsRef<str>) -> Self {
        self.lang_inner(tag.as_ref());
        self
    }

    /// In-place form of [`El::lang`].
    pub fn set_lang(&mut self, tag: impl AsRef<str>) {
        self.lang_inner(tag.as_ref());
    }

    #[inline(never)]
    fn lang_inner(&mut self, tag: &str) {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            self.cold_mut().lang = Some(None);
        } else if let Ok(lang) = crate::text::Language::parse(trimmed) {
            self.cold_mut().lang = Some(Some(lang));
        }
    }

    /// The canonical BCP 47 language tag explicitly set on this element via [`El::lang`], or
    /// `None` when inherited or cleared.
    pub fn lang_ref(&self) -> Option<&str> {
        self.cold.rare_get()?.lang.as_ref()?.as_ref().map(crate::text::Language::as_str)
    }
}

/// Flattens overlapping `SpanStyle::span_lang` intervals (later wins) into sorted, disjoint,
/// coalesced `(start, end, Language)` ranges.
#[cfg(any(feature = "a11y-tree", feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn flatten_lang_ranges(span_styles: &[crate::text::SpanStyle]) -> Vec<(usize, usize, crate::text::Language)> {
    let mut bounds = Vec::with_capacity(span_styles.len() * 2);
    let mut active_src: Vec<(usize, usize, crate::text::Language)> = Vec::new();
    for s in span_styles {
        let (a, b) = (s.start() as usize, s.end() as usize);
        if a < b
            && let Some(lang) = s.span_lang()
        {
            bounds.push(a);
            bounds.push(b);
            active_src.push((a, b, lang));
        }
    }
    if active_src.is_empty() {
        return Vec::new();
    }
    rune_core::sort::sort_usize(&mut bounds);
    bounds.dedup();
    let mut out: Vec<(usize, usize, crate::text::Language)> = Vec::with_capacity(bounds.len());
    for w in bounds.windows(2) {
        let (a, b) = (w[0], w[1]);
        let mut chosen = None;
        for &(sa, sb, lang) in &active_src {
            if sa <= a && sb >= b {
                chosen = Some(lang);
            }
        }
        let Some(lang) = chosen else { continue };
        if let Some(last) = out.last_mut()
            && last.1 == a
            && last.2 == lang
        {
            last.1 = b;
        } else {
            out.push((a, b, lang));
        }
    }
    out
}


/// Whether any [`TextHighlight`](crate::text::TextHighlight) carries a non-empty semantic `mark`
/// range for assistive technologies.
#[cfg(any(feature = "a11y-tree", feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[inline]
#[doc(hidden)] pub fn has_marked_highlight(highlights: &[crate::text::TextHighlight]) -> bool {
    highlights.iter().any(|h| h.mark && h.start < h.end)
}

/// Flattens overlapping marked [`TextHighlight`](crate::text::TextHighlight) intervals into sorted,
/// disjoint, coalesced `(start, end)` UTF-8 byte ranges.
#[cfg(any(feature = "a11y-tree", feature = "json", target_arch = "wasm32", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub fn flatten_mark_ranges(highlights: &[crate::text::TextHighlight]) -> Vec<(usize, usize)> {
    let mut raw: Vec<(usize, usize)> = highlights
        .iter()
        .filter(|h| h.mark && h.start < h.end)
        .map(|h| (h.start as usize, h.end as usize))
        .collect();
    if raw.len() <= 1 {
        return raw;
    }
    rune_core::sort::small_sort_unstable_by(&mut raw, |a, b| a < b);
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(raw.len());
    for (a, b) in raw {
        if let Some(last) = out.last_mut()
            && a <= last.1
        {
            last.1 = last.1.max(b);
        } else {
            out.push((a, b));
        }
    }
    out
}

/// Where an element sits in its parent: where its parent's flow puts it, or where left-to-right
/// layout does whatever the flow (`El::unmirrored`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Pin {
    #[default]
    Flowing,
    Physical,
}

impl Pin {
    #[doc(hidden)] pub fn of(el: &El) -> Pin {
        if el.cold.get().is_some_and(|c| c.unmirrored) { Pin::Physical } else { Pin::Flowing }
    }
}

/// What an element says about its own direction, the event that steps its parent's flow to its.
#[doc(hidden)] pub enum DirEvent<'a> {
    /// No `El::dir`: it takes its parent's.
    Inherit,
    /// `El::dir(Ltr)` or `El::dir(Rtl)`.
    Set(Flow),
    /// `El::dir(Auto)`: its first strong character decides, its parent's flow when none does.
    Auto(&'a El),
}

impl<'a> DirEvent<'a> {
    #[doc(hidden)] pub fn of(el: &'a El) -> DirEvent<'a> {
        // Byte-order text/fields stay strictly LTR regardless of ancestor direction or Ctrl+Shift.
        if el.text.as_ref().is_some_and(|t| t.dir() == TextDir::ByteOrder)
            || el.cold.input.as_ref().is_some_and(|i| i.edit.is_byte_order())
        {
            return DirEvent::Set(Flow::Ltr);
        }
        // A field Ctrl+Shift set lays out that way, its padding and placeholder with it.
        if let Some(flow) = el.cold.input.as_ref().and_then(|i| i.edit.forced_dir()) {
            return DirEvent::Set(flow);
        }
        match el.flags.dir() {
            None => DirEvent::Inherit,
            Some(Direction::Ltr) => DirEvent::Set(Flow::Ltr),
            Some(Direction::Rtl) => DirEvent::Set(Flow::Rtl),
            Some(Direction::Auto) => DirEvent::Auto(el),
        }
    }
}

/// What flattening does to an element once its flow is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DirEffect {
    /// Left to right: as authored.
    Keep,
    /// Right to left: its own left and right sides (`mirror_visual`) and its anchored
    /// overlay's side (`mirror_anchor`) swap.
    Mirror,
}

/// One step down the tree: the parent's flow and the element's own direction give its flow,
/// and what it has to mirror.
#[doc(hidden)] pub fn step(parent: Flow, event: DirEvent<'_>) -> (Flow, DirEffect) {
    let flow = match event {
        DirEvent::Inherit => parent,
        DirEvent::Set(flow) => flow,
        // With no strong character (empty, digits, a path alone) it reads the way its parent
        // does: an empty field in an Arabic window starts at the right.
        DirEvent::Auto(el) => match first_strong(el) {
            Some(Direction::Rtl) => Flow::Rtl,
            Some(_) => Flow::Ltr,
            None => parent,
        },
    };
    let effect = match flow {
        Flow::Ltr => DirEffect::Keep,
        Flow::Rtl => DirEffect::Mirror,
    };
    (flow, effect)
}

/// The first strong direction in `el`'s text, then its children's in order, skipping children
/// that set their own direction.
fn first_strong(el: &El) -> Option<Direction> {
    // A by-paragraph field reads as a `contenteditable` with `dir="auto"`: its text across its
    // lines, each mention pill (a `dir="auto"` span) skipped, and none while it's empty (its
    // placeholder is another element).
    if let (Some(t), Some(inp)) = (&el.text, el.cold.input.as_deref())
        && matches!(t.dir(), TextDir::Plaintext(_))
    {
        let content = t.display_str(Some(inp));
        let mut at = 0;
        for p in t.cold.pills.iter().map(|p| (p.start as usize, p.end as usize)).chain([(content.len(), content.len())]) {
            if let Some(d) = content.get(at..p.0).and_then(|s| first_strong_char(s, true)) {
                return Some(d);
            }
            at = at.max(p.1);
        }
        return None;
    }
    if let Some(t) = &el.text
        && let Some(d) = Direction::of(t.display_str(el.cold.input.as_deref()))
    {
        return Some(d);
    }
    // An empty field reads its placeholder, as the placeholder shows in its place.
    if let Some(i) = el.cold.input.as_ref().filter(|i| !i.edit.is_secure())
        && let Some(d) = Direction::of(if i.edit.text.is_empty() { &i.placeholder } else { &i.edit.text })
    {
        return Some(d);
    }
    el.all_children().filter(|c| c.flags.dir().is_none()).find_map(first_strong)
}

/// Negates the horizontal offset (`x`) of each shadow in `shadows` for right-to-left layout,
/// preserving `0.0` so zero-offset shadows never pick up `-0.0`.
#[inline]
#[doc(hidden)] pub fn mirror_shadows(shadows: &mut [Shadow]) {
    for sh in shadows {
        if sh.x != 0.0 {
            sh.x = -sh.x;
        }
    }
}

/// Mirrors what a right-to-left element draws on its own left and right: corner radii, border
/// sides, soft clip edges, an angled linear gradient's run, and (unless `El::unmirrored` keeps
/// it physical) horizontal box-shadow offsets.
#[doc(hidden)] pub fn mirror_visual(vis: &mut Visual, pin: Pin) {
    // Uniform corners (most boxes) and no extras: nothing to mirror, nothing touched.
    if vis.radius.is_nan() {
        let [tl, tr, br, bl] = vis.radii();
        vis.set_radii([tr, tl, bl, br]);
    }
    let Some(cold) = vis.cold.get() else { return };
    let turns = cold.mirror_rtl && (cold.rotate != 0.0 || cold.icon_turn != 0.0);
    let shadows = pin == Pin::Flowing && cold.shadows.iter().any(|sh| sh.x != 0.0);
    let flips = turns || shadows || cold.border_sides.is_some() || cold.clip.is_some() || cold.clip_corners.is_some()
        || cold.mask.is_some()
        || cold.radial.as_ref().is_some_and(|r| matches!(r.geometry, GradientGeometry::Linear { .. }));
    if !flips {
        return;
    }
    let cold = vis.cold_mut();
    if cold.mirror_rtl {
        // A mirrored drawing turns the other way.
        cold.rotate = -cold.rotate;
        cold.icon_turn = -cold.icon_turn;
    }
    if shadows {
        mirror_shadows(cold.shadows.make_mut());
    }
    if let Some(r) = &mut cold.radial
        && let GradientGeometry::Linear { angle } = &mut r.geometry
    {
        // CSS angles run clockwise from up: a left-to-right ramp runs right to left.
        *angle = -*angle;
    }
    if let Some(mask) = &mut cold.mask && mask.angle != 0.0 {
        mask.angle = -mask.angle;
    }
    if let Some([t, r, b, l]) = cold.border_sides {
        cold.border_sides = Some([t, l, b, r]);
    }
    if let Some([l, t, r, b]) = cold.clip {
        cold.clip = Some([r, t, l, b]);
    }
    if let Some([tl, tr, br, bl]) = cold.clip_corners {
        cold.clip_corners = Some([tr, tl, bl, br]);
    }
}
/// Mirrors `Side::Left` and `Side::Right` in right-to-left layout.
#[doc(hidden)] pub fn mirror_side(s: Side) -> Side {
    match s {
        Side::Left => Side::Right,
        Side::Right => Side::Left,
        other => other,
    }
}

/// An anchored overlay's placement as a right-to-left element means it: `Left` and `Right`
/// swap, and along a `Top` or `Bottom` side so do `Start` and `End`.
#[doc(hidden)] pub fn mirror_anchor(a: &mut Anchor) {
    a.side = mirror_side(a.side);
    if matches!(a.side, Side::Top | Side::Bottom) {
        a.align = match a.align {
            Align::Start => Align::End,
            Align::End => Align::Start,
            Align::Center => Align::Center,
        };
    }
}
