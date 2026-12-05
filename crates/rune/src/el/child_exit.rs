//! `El::child_exit` and `El::child_exit_motion`: children removed in a commit leave the way that
//! commit says.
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
    /// transitions.
    pub fn child_exit(mut self, t: Transition) -> Self {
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
        self.vis.cold_mut().child_exit_motion = Some(Box::new(exit.into()));
        self
    }
}
