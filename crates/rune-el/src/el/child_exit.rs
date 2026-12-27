//! `El::child_exit`, `El::child_exit_motion`, `El::child_exit_opacity_motion`, and
//! `El::keep_own_exit`: children removed in a commit leave the way that commit says, unless a
//! child opts out to keep its own exit.
use rune_motion::{Anim, Transition};

use crate::el::El;

impl El {
    /// Children removed from this element leave with `t` instead of the transition from their
    /// last render. A node normally leaves the way it was last drawn, before anyone knew why it
    /// would go; a rolling counter's old digit has to leave the way the new one enters, which
    /// only the commit that removes it knows. Set it on each build with that build's direction.
    ///
    /// A removed child that set [`El::transition_motion`] keeps its explicit exit curve unless
    /// this element also sets [`El::child_exit_motion`]; children without either curve override
    /// use `t.springs.exit`. Children still present, and those already leaving, keep their own
    /// transitions. A child can opt out with [`El::keep_own_exit`].
    pub fn child_exit(mut self, t: Transition) -> Self {
        if t.insertion.blur > 0.0 || t.removal.blur > 0.0 || t.insertion.scale != 1.0 || t.removal.scale != 1.0 { rune_core::render_used::mark_layer_effects(); } else { rune_core::render_used::mark_layer_isolation(); }
        self.vis.cold_mut().child_exit = Some(Box::new(t));
        self
    }

    /// Override the exit curve for children removed from this element in this commit, accepting
    /// any [`Anim`] (a timed [`Curve::tween`](crate::Curve::tween), a [`Spring`](crate::Spring),
    /// or [`Anim::INSTANT`]).
    ///
    /// Overrides both [`Transition::springs`] (from [`Self::child_exit`] or the child's own
    /// [`Self::transition`]) and any exit curve the child set with [`Self::transition_motion`].
    /// May be paired with [`Self::child_exit`] in either order, or used alone to override only
    /// the timing of a child's own transition. Children already leaving keep their running exit;
    /// instant/settle commits unmount at once, and Reduce Motion applies to presence tracks as
    /// usual (fading in place, capping timed curves at [`REDUCED_FADE`](rune_motion::REDUCED_FADE),
    /// and keeping [`Anim::INSTANT`] instant).
    ///
    /// ```
    /// use rune::{Curve, Easing, Transition, col};
    ///
    /// let parent = col()
    ///     .key("parent")
    ///     .child_exit(Transition::offset(-24.0, 0.0))
    ///     .child_exit_motion(Curve::tween(0.14, Easing::EASE_OUT));
    /// # drop(parent);
    /// ```
    pub fn child_exit_motion(mut self, exit: impl Into<Anim>) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.vis.cold_mut().child_exit_motion = Some(Box::new(exit.into()));
        self
    }

    /// Override the exit curve for the non-spatial effects lanes (`opacity`, including
    /// `opacity_window` / `fade_last`, and `blur`) of children removed from this element in this
    /// commit, accepting any [`Anim`].
    ///
    /// Leaves spatial exit lanes (`scale`, `offset`, `reveal`, and `draw`) on
    /// [`Self::child_exit_motion`], the child's [`Self::transition_motion`], or
    /// `Transition::springs`. Overrides any exit effects curve the child set with
    /// [`Self::transition_opacity_motion`]. May be paired with [`Self::child_exit`] and
    /// [`Self::child_exit_motion`] in any order, or used alone. Children already leaving keep
    /// their running exit; instant/settle commits unmount at once, and Reduce Motion applies to
    /// the effects track as usual.
    ///
    /// ```
    /// use rune::{Curve, Easing, Transition, col};
    ///
    /// let parent = col()
    ///     .key("parent")
    ///     .child_exit(Transition::scale(0.9))
    ///     .child_exit_opacity_motion(Curve::tween(0.10, Easing::EASE_IN));
    /// # drop(parent);
    /// ```
    pub fn child_exit_opacity_motion(mut self, exit: impl Into<Anim>) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.vis.cold_mut().child_exit_opacity_motion = Some(Box::new(exit.into()));
        self
    }

    /// Leave with this element's own transition and exit curves, even under a parent's
    /// [`El::child_exit`], [`El::child_exit_motion`], or [`El::child_exit_opacity_motion`].
    ///
    /// Pair with [`Transition::none`] to disappear on the commit that removes this element while
    /// siblings still follow the parent's exit, or with any other [`El::transition`] to keep that
    /// exit (including when the parent sets `child_exit(Transition::none())`). Instant commits
    /// (`Tx::instant`) and [`El::instant_changes`] still remove the element at once.
    pub fn keep_own_exit(mut self) -> Self {
        self.vis.cold_mut().keep_own_exit = true;
        self
    }
}
