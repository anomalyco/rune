//! Hover card (`@opencode/ui` components/hover-card): rich preview content anchored beside
//! its trigger, with configurable placement, gutter, width, surface hover and ARIA attributes.

use rune::{Color, El, Transition, Tx, TxHandler, col};

use super::overlay::{Placement, anchor_origin};
use super::popover::{PopupSurface, raised_with};
use crate::Kit;

type HoverHook = Box<dyn FnOnce(crate::headless::HoverCard) -> crate::headless::HoverCard>;

#[derive(Clone, Debug, Default, PartialEq)]
enum HoverCardAnchor {
    #[default]
    Trigger,
    Key(String),
    Rect([f32; 4]),
}

/// A hover card: rich preview content anchored beside its trigger.
pub struct HoverCard {
    key: String,
    anchor: HoverCardAnchor,
    trigger: Option<El>,
    body: Vec<El>,
    open: bool,
    placement: Placement,
    gutter: f32,
    boundary: Option<String>,
    min_width: f32,
    max_width: f32,
    width: Option<f32>,
    hover: Option<HoverHook>,
    trigger_focus: Option<HoverHook>,
    escape: Option<TxHandler>,
    described_by: bool,
    role: Option<&'static str>,
    label: Option<String>,
    surface: PopupSurface,
}

impl HoverCard {
    #[inline]
    pub fn new(key: impl Into<String>) -> HoverCard {
        Self::new_owned(key.into())
    }

    fn new_owned(key: String) -> HoverCard {
        HoverCard {
            key,
            anchor: HoverCardAnchor::Trigger,
            trigger: None,
            body: Vec::new(),
            open: false,
            placement: Placement::Bottom,
            gutter: 4.0,
            boundary: None,
            min_width: 200.0,
            max_width: 320.0,
            width: None,
            hover: None,
            trigger_focus: None,
            escape: None,
            described_by: true,
            role: None,
            label: None,
            surface: PopupSurface::default(),
        }
    }
    pub fn trigger(mut self, t: El) -> Self {
        self.trigger = Some(t);
        self
    }
    /// Anchors the open card to an independently keyed element instead of `{key}-trigger`, for
    /// mounting via [`Self::build_overlay`]. Passing an empty string restores `{key}-trigger`.
    /// Replaces any prior [`Self::anchor_rect`] (last call wins).
    pub fn anchor_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.anchor = if key.is_empty() { HoverCardAnchor::Trigger } else { HoverCardAnchor::Key(key) };
        self
    }
    /// Anchors the open card to an explicit window-point rect `[x, y, w, h]` via
    /// [`El::anchored_rect_fit`](rune::El::anchored_rect_fit), for caret or canvas-anchored
    /// previews. Replaces any prior [`Self::anchor_key`] (last call wins).
    pub fn anchor_rect(mut self, rect: [f32; 4]) -> Self {
        self.anchor = HoverCardAnchor::Rect(rect);
        self
    }
    pub fn child(mut self, c: El) -> Self {
        self.body.push(c);
        self
    }
    pub fn open(mut self, o: bool) -> Self {
        self.open = o;
        self
    }
    pub fn placement(mut self, p: Placement) -> Self {
        self.placement = p;
        self
    }
    /// Gap in points between the trigger and the card surface (default 4).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").gutter(8.0);
    /// ```
    pub fn gutter(mut self, g: f32) -> Self {
        self.gutter = g;
        self
    }
    /// Keeps the open hover card inside the element keyed `key` (intersected with the window) when
    /// it flips, aligns, clamps, and fits ([`El::anchored_in`](rune::El::anchored_in)) — for
    /// example a pane, split region, or safe area left free by system bars and an on-screen
    /// keyboard.
    ///
    /// Passing an empty string clears any previously configured boundary and returns to clamping
    /// against the full window (matching [`Menu::boundary`](crate::Menu::boundary) and
    /// [`PopupList::boundary`](crate::PopupList::boundary)). Falls back to the window when no
    /// element with `key` is mounted.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").boundary("safe-area");
    /// ```
    pub fn boundary(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.boundary = (!key.is_empty()).then_some(key);
        self
    }
    /// Minimum width of the card surface in points (default 200). Overridden by [`Self::width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").min_width(140.0);
    /// ```
    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }
    /// Maximum width of the card surface in points (default 320; lower [`Self::min_width`] as
    /// well to allow cards narrower than 200). Overridden by [`Self::width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").max_width(420.0);
    /// ```
    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = w;
        self
    }
    /// Fixes the card surface width in points, overriding [`Self::min_width`] and
    /// [`Self::max_width`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").width(260.0);
    /// ```
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }
    /// Called with `true` when the pointer enters the open card surface and `false` when it
    /// leaves (descendants included, so hovering controls inside the card does not leave).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// struct App { card_hovered: bool }
    /// let _card = HoverCard::new("preview").on_hover(|s: &mut App, over| s.card_hovered = over);
    /// ```
    pub fn on_hover<S: 'static>(mut self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.hover = Some(Box::new(move |c| c.on_hover(f)));
        self
    }
    /// [`Self::on_hover`] with the change's [`Tx`], for cancelling or scheduling close timers
    /// while the pointer moves between the trigger and the card surface.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::Tx;
    /// use rune_kit::HoverCard;
    ///
    /// struct App { card_hovered: bool }
    /// let _card = HoverCard::new("preview").on_hover_tx(|s: &mut App, over, _tx: &mut Tx| {
    ///     s.card_hovered = over;
    /// });
    /// ```
    pub fn on_hover_tx<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.hover = Some(Box::new(move |c| c.on_hover_tx(f)));
        self
    }
    /// Called with `true` when keyboard focus enters the trigger or open card subtree and `false`
    /// when it leaves both, mirroring hover-open for keyboard users.
    pub fn on_trigger_focus<S: 'static>(mut self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.trigger_focus = Some(Box::new(move |c| c.on_trigger_focus(f)));
        self
    }
    /// [`Self::on_trigger_focus`] with the change's [`Tx`].
    pub fn on_trigger_focus_tx<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.trigger_focus = Some(Box::new(move |c| c.on_trigger_focus_tx(f)));
        self
    }
    /// Called when `Escape` is pressed while the card is open, letting callers dismiss it without
    /// moving the pointer or keyboard focus (WCAG 1.4.13).
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::new(f))
    }
    /// Installs a pre-erased `Escape` dismissal [`TxHandler`].
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self {
        self.escape = Some(handler);
        self
    }
    /// Whether the trigger sets `aria-describedby` pointing to the open card surface (`true` by
    /// default).
    pub fn described_by(mut self, enabled: bool) -> Self {
        self.described_by = enabled;
        self
    }
    /// Accessible role for the open card surface (for example `"dialog"`, `"region"`, `"note"`,
    /// `"tooltip"`, or `"group"`). Defaults to non-modal `"dialog"` when [`Self::label`] is
    /// non-blank, and `"group"` when unnamed so cards never expose unnamed ARIA dialogs. Blank
    /// values restore the default. Does not trap focus or hide background elements.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").role("dialog").label("File preview");
    /// ```
    pub fn role(mut self, r: &'static str) -> Self {
        self.role = (!r.trim().is_empty()).then_some(r);
        self
    }
    /// Accessible name for the open card surface (ARIA `aria-label`).
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::HoverCard;
    ///
    /// let _card = HoverCard::new("preview").label("File preview");
    /// ```
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = crate::nonblank(l);
        self
    }
    /// Blurs what the window draws behind the card surface ([`El::backdrop_blur`](rune::El::backdrop_blur)),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `popup_backdrop`. `0.0` turns blur off;
    /// negative or non-finite values clamp to `0.0`.
    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.surface = self.surface.backdrop_blur(sigma);
        self
    }
    /// Replaces the card's surface fill colour (for example a translucent tint over
    /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop`.
    pub fn surface_fill(mut self, fill: Color) -> Self {
        self.surface = self.surface.surface_fill(fill);
        self
    }
    fn into_headless(self, k: &Kit) -> crate::headless::HoverCard {
        let mut floating = crate::headless::FloatingPlacement::new(self.placement).gap(self.gutter);
        if let Some(boundary) = self.boundary {
            floating = floating.boundary(boundary);
        }
        let mut card = crate::headless::HoverCard::new(self.key.as_str())
            .open(self.open)
            .described_by(self.described_by)
            .floating(floating);
        card = match self.anchor {
            HoverCardAnchor::Trigger => card,
            HoverCardAnchor::Key(key) => card.anchor_key(key),
            HoverCardAnchor::Rect(rect) => card.anchor_rect(rect),
        };
        if let Some(t) = self.trigger {
            card = card.trigger(t);
        }
        // Attach before the closed early return so focusing the trigger while closed can open it.
        if let Some(trigger_focus) = self.trigger_focus {
            card = trigger_focus(card);
        }
        if !self.open {
            return card;
        }
        if let Some(r) = self.role.or_else(|| self.label.is_some().then_some("dialog")) {
            card = card.role(r);
        }
        if let Some(l) = self.label {
            card = card.label(l);
        }
        if let Some(hover) = self.hover {
            card = hover(card);
        }
        if let Some(escape) = self.escape {
            card = card.on_escape_handler(escape);
        }
        let content = match self.width {
            Some(w) => col().w(w.max(0.0)),
            None => col().min_w(self.min_width.max(0.0)).max_w(self.max_width.max(0.0)),
        }
        .child(col().padding(4.0).children(self.body));
        let (side, align) = self.placement.split();
        let surface = raised_with(k, content, k.radius.lg, self.surface)
            .transition(Transition::scale_anchor(0.96, anchor_origin(side, align)))
            .token_motion(k.motion.overlay);
        card.content(surface)
    }
    /// Pushes only the open hover card surface into `layer` without rendering a trigger wrapper,
    /// for cards anchored via [`Self::anchor_key`] or [`Self::anchor_rect`]. Does nothing while
    /// closed.
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        self.into_headless(k).build_overlay(layer);
    }
    /// Open on hover: the trigger reports entering (the app closes it on leaving or elsewhere).
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        self.into_headless(k).build(layer).w_full()
    }
}
