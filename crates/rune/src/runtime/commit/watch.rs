//! The runtime's side of `perf_warn`'s commit watch: why each of a frame's commits ran, for the
//! frame log and `RUNE_COMMIT_BUDGET_MS`, and what the commit warnings hear once a frame.
use super::*;

impl CommitState {
    #[inline]
    pub(super) fn begin_watch(&mut self, why: u16) {
        self.commit_why |= why;
        self.a11y_commit_why |= why;
        if crate::runtime::tooling_hooks::interaction_on() { self.watch.interaction.committed(why); }
        self.watch.cause = why;
    }

    #[inline]
    pub(super) fn end_watch(&mut self) {
        self.watch.cause = 0;
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn take_commit_why(&mut self) -> u16 {
        std::mem::take(&mut self.commit_why)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn clear_commit_why(&mut self) {
        self.commit_why = 0;
    }

    #[cfg(any(test, feature = "frame-profile"))]
    #[inline]
    pub(crate) fn commit_why(&self) -> u16 {
        self.commit_why
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(in crate::runtime) fn a11y_commit_why(&self) -> u16 {
        self.a11y_commit_why
    }

    #[inline]
    pub(in crate::runtime) fn note_a11y_commit_why(&mut self, why: u16) {
        self.a11y_commit_why |= why;
    }

    #[inline]
    pub(in crate::runtime) fn clear_a11y_commit_why(&mut self) {
        self.a11y_commit_why = 0;
    }

    /// A committing measure pass ran the app's view (as opposed to a pure relayout or
    /// virtual-row remount).
    #[inline]
    pub(super) fn note_view_commit(&mut self) {
        self.view_commits = self.view_commits.saturating_add(1);
    }

    /// View-running commits completed so far.
    #[inline]
    pub(in crate::runtime) fn view_commits(&self) -> u64 {
        self.view_commits
    }

    /// After a frame's commits, scroll requests and same-frame visible-rows handlers: whether the
    /// view ran since `view_commits0`, while a viewport scrolled; `instant` is the viewport an
    /// instant scroll it asked for moves.
    #[cfg(debug_assertions)]
    pub(in crate::runtime) fn watch_frame(&mut self, view_commits0: u64, scrolling: bool, instant: Option<&str>) {
        self.watch.meter.frame_ends(scrolling, self.view_commits != view_commits0, instant);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El {
        crate::el().key("root").size(80.0, 60.0)
    }

    #[test]
    fn view_commits_tracks_rebuilds_and_matches_present_view_commits() {
        let mut rt = crate::Runtime::new((), view, (80.0, 60.0), Env::default());
        assert_eq!(rt.core().commit.view_commits(), 0);
        assert_eq!(rt.present_view_commits(), 0);

        rt.frame(0.0);
        assert_eq!(rt.core().commit.view_commits(), 1);
        assert_eq!(rt.present_view_commits(), rt.core().commit.view_commits());

        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().commit.view_commits(), 1);
        assert_eq!(rt.present_view_commits(), 1);

        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().commit.view_commits(), 2);
        assert_eq!(rt.present_view_commits(), rt.core().commit.view_commits());
    }
}
