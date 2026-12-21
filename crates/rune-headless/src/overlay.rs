//! Non-visual overlay placement, standard sub-element key helpers, outside-press scrims, and
//! modal dismissal wrappers.

use rune::{Align, El, PointerHandler, Side, Tx, TxHandler, el, row};

/// Where an overlay sits relative to its trigger (Kobalte/Floating UI's 12 placements).
///
/// ```
/// use rune_headless::{FloatingPlacement, Placement};
///
/// let _fp = FloatingPlacement::new(Placement::LeftStart);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    Top,
    TopStart,
    TopEnd,
    Bottom,
    BottomStart,
    BottomEnd,
    Left,
    /// To the left of its trigger, top-aligned with the trigger's start edge.
    ///
    /// ```
    /// use rune_headless::{FloatingPlacement, Placement};
    ///
    /// let r = FloatingPlacement::new(Placement::LeftStart)
    ///     .gap(4.0)
    ///     .compute([200.0, 100.0, 260.0, 130.0], (80.0, 40.0), (400.0, 300.0))
    ///     .rect;
    /// assert_eq!(r, [116.0, 100.0, 196.0, 140.0]);
    /// ```
    LeftStart,
    /// To the left of its trigger, bottom-aligned with the trigger's end edge.
    ///
    /// ```
    /// use rune_headless::{FloatingPlacement, Placement};
    ///
    /// let r = FloatingPlacement::new(Placement::LeftEnd)
    ///     .gap(4.0)
    ///     .compute([200.0, 100.0, 260.0, 130.0], (80.0, 40.0), (400.0, 300.0))
    ///     .rect;
    /// assert_eq!(r, [116.0, 90.0, 196.0, 130.0]);
    /// ```
    LeftEnd,
    Right,
    RightStart,
    /// To the right of its trigger, bottom-aligned with the trigger's end edge.
    ///
    /// ```
    /// use rune_headless::{FloatingPlacement, Placement};
    ///
    /// let r = FloatingPlacement::new(Placement::RightEnd)
    ///     .gap(4.0)
    ///     .compute([40.0, 100.0, 100.0, 130.0], (80.0, 40.0), (400.0, 300.0))
    ///     .rect;
    /// assert_eq!(r, [104.0, 90.0, 184.0, 130.0]);
    /// ```
    RightEnd,
}

impl Placement {
    /// Splits this placement into its primary [`Side`] and cross-axis [`Align`].
    pub const fn split(self) -> (Side, Align) {
        match self {
            Placement::Top => (Side::Top, Align::Center),
            Placement::TopStart => (Side::Top, Align::Start),
            Placement::TopEnd => (Side::Top, Align::End),
            Placement::Bottom => (Side::Bottom, Align::Center),
            Placement::BottomStart => (Side::Bottom, Align::Start),
            Placement::BottomEnd => (Side::Bottom, Align::End),
            Placement::Left => (Side::Left, Align::Center),
            Placement::LeftStart => (Side::Left, Align::Start),
            Placement::LeftEnd => (Side::Left, Align::End),
            Placement::Right => (Side::Right, Align::Center),
            Placement::RightStart => (Side::Right, Align::Start),
            Placement::RightEnd => (Side::Right, Align::End),
        }
    }

    /// Reconstructs a [`Placement`] from its [`Side`] and [`Align`].
    pub const fn from_parts(side: Side, align: Align) -> Self {
        match (side, align) {
            (Side::Top, Align::Center) => Placement::Top,
            (Side::Top, Align::Start) => Placement::TopStart,
            (Side::Top, Align::End) => Placement::TopEnd,
            (Side::Bottom, Align::Center) => Placement::Bottom,
            (Side::Bottom, Align::Start) => Placement::BottomStart,
            (Side::Bottom, Align::End) => Placement::BottomEnd,
            (Side::Left, Align::Center) => Placement::Left,
            (Side::Left, Align::Start) => Placement::LeftStart,
            (Side::Left, Align::End) => Placement::LeftEnd,
            (Side::Right, Align::Center) => Placement::Right,
            (Side::Right, Align::Start) => Placement::RightStart,
            (Side::Right, Align::End) => Placement::RightEnd,
        }
    }

    /// Returns this placement flipped to the opposite side while preserving alignment.
    pub const fn opposite_side(self) -> Self {
        let (side, align) = self.split();
        let opp = match side {
            Side::Top => Side::Bottom,
            Side::Bottom => Side::Top,
            Side::Left => Side::Right,
            Side::Right => Side::Left,
        };
        Self::from_parts(opp, align)
    }
}

/// A transparent full-window press target under an open overlay: pressing outside closes it.
pub fn scrim<S: 'static>(key: impl Into<String>, close: impl Fn(&mut S) + 'static) -> El {
    scrim_tx(key, move |s: &mut S, _| close(s))
}

/// [`scrim`] whose close callback receives the change's [`Tx`], so an outside press can focus,
/// scroll, or announce in the same commit.
///
/// ```
/// use rune::Tx;
/// use rune_headless::scrim_tx;
///
/// struct App { open: bool }
/// let _scrim = scrim_tx("popover-scrim", |s: &mut App, tx: &mut Tx| {
///     s.open = false;
///     tx.focus("after", tx.by_keys());
/// });
/// ```
pub fn scrim_tx<S: 'static>(key: impl Into<String>, close: impl Fn(&mut S, &mut Tx) + 'static) -> El {
    scrim_handler(key, TxHandler::new(close))
}

/// [`scrim_tx`] accepting a pre-erased [`TxHandler`].
pub fn scrim_handler(key: impl Into<String>, close: TxHandler) -> El {
    let key: String = key.into();
    let secondary = close.clone();
    el().key(key).role("none").absolute(0.0, 0.0).w_full().h_full()
        .on_press(close)
        .on_secondary_press_local_handler(PointerHandler::from_erased(move |s, _, tx| {
            secondary.call(s, tx);
        }))
}

/// Makes an open surface modal: it takes focus, Escape and outside presses dismiss it, and
/// focus returns to the trigger when it closes.
pub type Modal = Box<dyn FnOnce(El) -> El>;

/// Standard overlay trigger sub-element key: `{key}-trigger`.
pub fn trigger_key(key: &str) -> String {
    [key, "-trigger"].concat()
}

/// Standard overlay scrim sub-element key: `{key}-scrim`.
pub fn scrim_key(key: &str) -> String {
    [key, "-scrim"].concat()
}

/// Standard overlay content sub-element key: `{key}-content`.
pub fn content_key(key: &str) -> String {
    [key, "-content"].concat()
}

/// Wraps an optional trigger element in its keyed anchor row (`{key}-trigger`).
pub fn anchor_trigger(anchor_key: String, trigger: Option<El>) -> El {
    row().key(anchor_key).children(trigger)
}

/// The outside-press scrim and the modal wrapper for a close request.
pub fn dismissal<S: 'static>(key: String, close: impl Fn(&mut S) + 'static) -> (El, Modal) {
    dismissal_tx(key, move |s: &mut S, _| close(s))
}

/// [`dismissal`] whose close callback receives the change's [`Tx`].
pub fn dismissal_tx<S: 'static>(key: String, close: impl Fn(&mut S, &mut Tx) + 'static) -> (El, Modal) {
    dismissal_handler(key, TxHandler::new(close))
}

/// [`dismissal_tx`] accepting a pre-erased [`TxHandler`].
pub fn dismissal_handler(key: String, close: TxHandler) -> (El, Modal) {
    let outside = close.clone();
    (
        scrim_handler(key, outside),
        Box::new(move |e: El| e.modal_handler(true, close)),
    )
}
