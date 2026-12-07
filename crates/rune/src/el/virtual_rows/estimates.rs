//! Unmeasured-only per-item extent estimates on [`El`]: [`El::virtual_row_estimates`] and
//! [`El::virtual_row_estimates_version`].

use super::RowHeights;
use crate::El;

impl El {
    /// Supplies an unmeasured-only main-axis extent estimate for each item index `0..count` in a
    /// virtual list ([`El::virtual_rows`], [`El::virtualize`], [`El::virtual_cols`], or
    /// [`El::virtual_grid`]).
    ///
    /// Return either an `f32` when every item has an estimate, or an `Option<f32>` (`Some(est)`
    /// for estimated items, `None` to fall back to the uniform estimate passed to `virtual_rows`
    /// / `virtualize`).
    ///
    /// # Priority order
    ///
    /// For each row `r`, Rune resolves the effective main-axis extent in strict order:
    /// 1. Exact measured layout extent, once the row has mounted and laid out.
    /// 2. Authoritative known extent from [`El::virtual_row_heights`] (when `Some(h)`).
    /// 3. Per-row estimate from this callback (when `Some(est)` with finite `0.0 < est <= 1_000_000.0`).
    /// 4. The list's uniform `estimated_row_height` (or `estimated_col_width` / `cell_size.1`).
    ///
    /// # Non-clearing guarantee
    ///
    /// Unlike [`El::virtual_row_heights`], which treats a changed value as an authoritative
    /// invalidation and clears cached measurements, changing an estimate (`None -> Some(est)`,
    /// `Some(a) -> Some(b)`, or `Some(est) -> None`) **never** clears an already-measured row's
    /// height and **never** overrides an authoritative known height. Use this for heuristic
    /// cold-open estimates (such as text-length estimates in a chat transcript) so scrolled-up
    /// readers do not experience scroll jumps when estimates drift, a streaming row settles, or
    /// an external height cache evicts a measured row.
    ///
    /// # Sanitization and lower-bound preference
    ///
    /// - Non-finite values (`NaN`, `±∞`), values `<= 0.0`, and values `> 1_000_000.0` are ignored
    ///   (treated as `None`, falling back to the uniform estimate) without panicking, preventing
    ///   `f32` prefix-sum precision loss or overflow. On whole-row columns, valid values round to
    ///   whole points with a floor of `1.0`.
    /// - Prefer conservative **lower-bound** estimates. Under-estimating simply mounts a few
    ///   extra rows in a single pass, whereas over-estimating leaves the viewport uncovered after
    ///   layout and triggers retry passes; past eight retries Rune runs a forced pass that mounts
    ///   every row in the list.
    /// - For [`El::virtual_grid`], each wrapped grid row takes the maximum valid estimate among
    ///   the items in that row.
    /// - Unlike [`El::virtual_row_heights`], estimates do not opt the viewport into proportional
    ///   resize rescaling, and scroll anchoring still prefers measured then known rows over
    ///   unmeasured estimates.
    ///
    /// ```
    /// # use rune::{El, GrowthSpec, ScrollSpec, col, el};
    /// # struct Message { id: String, est_height: f32 }
    /// # struct Chat { messages: Vec<Message>, est_version: u64 }
    /// # let s = Chat { messages: vec![Message { id: "m0".into(), est_height: 160.0 }], est_version: 1 };
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: true }).grow(1.0).child(
    ///     col().key("messages").growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             s.messages.len(),
    ///             80.0,
    ///             |s: &Chat, i| s.messages[i].id.as_str().into(),
    ///             |s: &Chat, i| el().w_full().h(s.messages[i].est_height),
    ///         )
    ///         .virtual_row_estimates(|s: &Chat, i| s.messages[i].est_height)
    ///         .virtual_row_estimates_version(s.est_version),
    /// )
    /// # ;
    /// ```
    pub fn virtual_row_estimates<S: 'static, H: Into<Option<f32>>>(
        mut self,
        estimate: impl Fn(&S, usize) -> H + 'static,
    ) -> Self {
        self.cold_mut().virtual_row_estimates = Some(RowHeights::new(estimate));
        self
    }

    /// Tells [`El::virtual_row_estimates`] its per-row estimates are unchanged while `version`
    /// (together with row count, keys, grid column count, display/text scale, zoom, languages,
    /// icon swap size, cross-axis size and any `Tracked` values read by the callback) matches
    /// the last scan, so steady frames skip the `0..count` scan. Already-measured rows are
    /// skipped even when `version` bumps. On non-grid [`El::virtual_rows_append_only`] growth
    /// with an unchanged `version`, only the appended suffix is queried.
    pub fn virtual_row_estimates_version(mut self, version: impl std::hash::Hash) -> Self {
        self.cold_mut().virtual_row_estimates_version = Some(crate::memo::hash_of(&version));
        self
    }
}
