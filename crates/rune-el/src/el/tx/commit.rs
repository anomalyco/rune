//! What a change does with motion: [`Commit`], from `Tx::instant`, `Tx::animated` and
//! `Tx::settle`, and the [`MotionSource`] its layout moves on.

use rune_motion::{Anim, Spring};

/// What a change does with motion, from `Tx::instant`, `Tx::animated` and `Tx::settle`, where
/// the last call in a handler wins. Two facts live in it so neither can disagree with the
/// other: whether this change's own layout applies at once, and whether it lands every running
/// track. `settle` then `animated` keeps the second without the first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Commit {
    /// Animate this change; motion an earlier change set going keeps running.
    #[default]
    Animate,
    /// Only the lack of an input cause made this commit instant. An explicit instant wins
    /// even over a request to animate a list's tail.
    Unprompted,
    /// Apply this change at once; motion an earlier change set going keeps running.
    Instant,
    /// Apply this change at once and land every running track, pinning stick-to-bottom viewports
    /// to their end (`Tx::settle` / `Runtime::settle_all`).
    Settle,
    /// Apply this change at once and land every running track without re-pinning scrolled-up
    /// stick-to-bottom viewports (a window uncovering, unhiding or restoring).
    SettleKeepScroll,
    /// Land every running track, and still animate this change's own layout: `settle` then
    /// `animated`.
    SettleAnimated,
    /// Land every running track without re-pinning scrolled-up stick-to-bottom viewports, and still
    /// animate this change's own layout: `settle_keep_scroll` then `animated`.
    SettleAnimatedKeepScroll,
}

impl Commit {
    #[doc(hidden)] pub fn trace_name(self, unprompted: bool) -> &'static str {
        match (self, unprompted) {
            (Self::Unprompted, _) | (Self::Animate, true) => "unprompted",
            (Self::Animate, false) => "animate",
            (Self::Instant, _) => "instant",
            (Self::Settle, _) => "settle",
            (Self::SettleKeepScroll, _) => "settle-keep-scroll",
            (Self::SettleAnimated, _) => "settle-animated",
            (Self::SettleAnimatedKeepScroll, _) => "settle-animated-keep-scroll",
        }
    }

    #[doc(hidden)] pub fn without_input(self) -> Self {
        if self == Self::Animate { Self::Unprompted } else { self.instant() }
    }

    /// The two facts as one intent.
    #[doc(hidden)] pub fn new(snaps: bool, lands: bool) -> Commit {
        match (snaps, lands) {
            (false, false) => Commit::Animate,
            (true, false) => Commit::Instant,
            (true, true) => Commit::Settle,
            (false, true) => Commit::SettleAnimated,
        }
    }

    /// This change's own layout applies at once instead of moving on its spring.
    #[doc(hidden)] pub fn snaps(self) -> bool {
        matches!(self, Commit::Unprompted | Commit::Instant | Commit::Settle | Commit::SettleKeepScroll)
    }

    /// This change lands every running track: growth, reveals and motion.
    #[doc(hidden)] pub fn lands(self) -> bool {
        matches!(
            self,
            Commit::Settle
                | Commit::SettleKeepScroll
                | Commit::SettleAnimated
                | Commit::SettleAnimatedKeepScroll
        )
    }

    /// This change also re-pins stick-to-bottom viewports to their end (`Tx::settle` /
    /// `Runtime::settle_all`). A keep-scroll settle (`Commit::SettleKeepScroll` /
    /// `Commit::SettleAnimatedKeepScroll`) lands motion without throwing away a reader's
    /// scrolled-up position.
    #[doc(hidden)] pub fn pins_bottom(self) -> bool {
        matches!(self, Commit::Settle | Commit::SettleAnimated)
    }

    /// Set or clear the snap, keeping whether running tracks land and whether stick-to-bottom
    /// viewports stay unpinned.
    #[doc(hidden)] pub fn snap(self, snaps: bool) -> Commit {
        if self.lands() && !self.pins_bottom() {
            return if snaps { Commit::SettleKeepScroll } else { Commit::SettleAnimatedKeepScroll };
        }
        Commit::new(snaps, self.lands())
    }

    /// `Tx::instant`: this change applies at once.
    #[doc(hidden)] pub fn instant(self) -> Commit {
        self.snap(true)
    }

    /// `Tx::animated`: this change animates, while running tracks still land if they were asked
    /// to, and a later `instant` in the same change wins.
    #[doc(hidden)] pub fn animated(self) -> Commit {
        self.snap(false)
    }

    /// Two handlers' asks for one commit: either may snap, land, or pin stick-to-bottom viewports.
    #[doc(hidden)] pub fn merge(self, one: Commit) -> Commit {
        let snaps = self.snaps() || one.snaps();
        let lands = self.lands() || one.lands();
        let pins = self.pins_bottom() || one.pins_bottom();
        match (snaps, lands, pins) {
            (false, false, _) => Commit::Animate,
            (true, false, _) => Commit::Instant,
            (true, true, true) => Commit::Settle,
            (true, true, false) => Commit::SettleKeepScroll,
            (false, true, true) => Commit::SettleAnimated,
            (false, true, false) => Commit::SettleAnimatedKeepScroll,
        }
    }
}

/// The motion a change's layout moves on: `Tx::motion`'s spring, or a whole curve from
/// `Tx::motion_curve`. Read as one source, so the curve and the spring stand-in that only
/// spring-taking motion uses can never disagree.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum MotionSource {
    /// A spring, as Rune's layout springs normally are.
    Spring(Spring),
    /// A curve, with the zero-bounce spring of its duration for what the layout moves but only
    /// takes a spring (matched flights). Scroll requests aren't one: they glide on the spring
    /// they name.
    Curve { anim: Anim, spring: Spring },
}

impl MotionSource {
    /// `Tx::motion_curve`'s source: the curve, and its stand-in spring.
    #[doc(hidden)] pub fn curve(anim: Anim) -> MotionSource {
        let spring = match anim.curve {
            rune_motion::Curve::Spring(s) => s,
            c => Spring::new(c.logical_duration().max(0.01), 0.0),
        };
        MotionSource::Curve { anim, spring }
    }

    /// The spring this change's layout moves on.
    #[doc(hidden)] pub fn spring(self) -> Spring {
        match self {
            MotionSource::Spring(spring) | MotionSource::Curve { spring, .. } => spring,
        }
    }

    /// The curve this change's layout moves on, for what draws progress rather than stepping a
    /// spring.
    #[doc(hidden)] pub fn anim(self) -> Anim {
        match self {
            MotionSource::Spring(spring) => spring.into(),
            MotionSource::Curve { anim, .. } => anim,
        }
    }
}
