//! Bottom-up mipmap-degradation propagation during offscreen layer encoding.
//!
//! When a child layer fails mipmap generation (falling back to mip 0) or is reused without valid
//! mips, enclosing materialized layers that composite its output must skip recording `encode_sync`,
//! invalidate prior confirmation, and avoid being retained as cached so subsequent frames retry.

use std::sync::Arc;

use rune_alloc::SmallBuf;

use super::super::blur_atlas::PageCaptureMode;
use super::super::filter::{apply_nested_mip_outcome, record_layer_mipmaps, target_cache_ready};
use super::super::plan::{Disposition, Layer};
use super::super::{Layers, Target};
use super::{EncodeTracker, TargetEncodeSync};

/// Lazy per-plan-index degradation flags for bottom-up offscreen layer encoding.
///
/// Allocates nothing until a multi-mip child actually fails generation or is reused un-ready,
/// keeping the steady-state all-valid encode path allocation-free.
pub(crate) struct MipDegradedSet {
    flags: Option<Vec<bool>>,
    len: usize,
}

impl MipDegradedSet {
    #[inline]
    pub(crate) const fn new(len: usize) -> Self {
        Self { flags: None, len }
    }

    #[inline]
    pub(crate) fn is_degraded(&self, index: usize) -> bool {
        self.flags.as_ref().is_some_and(|f| f.get(index).copied().unwrap_or(false))
    }

    /// Marks the nearest materialized ancestor(s) consuming `index`, walking through pass-throughs
    /// (`Inline`, `InlineCutout`, and `ScrollFadeBlur`, whose unblurred interior composites
    /// straight into its parent) and stopping at isolated or skipped boundaries.
    pub(crate) fn mark_enclosing(&mut self, plan: &[Layer], disps: &[Disposition], index: usize) {
        let mut cur = plan.get(index).and_then(|l| l.parent);
        while let Some(p) = cur {
            match disps.get(p).copied().unwrap_or(Disposition::Skip) {
                Disposition::Skip => break,
                Disposition::Inline | Disposition::InlineCutout(_) | Disposition::InlineErase => {}
                disp => {
                    let flags = self.flags.get_or_insert_with(|| vec![false; self.len]);
                    if let Some(slot) = flags.get_mut(p) {
                        *slot = true;
                    }
                    if !matches!(disp, Disposition::ScrollFadeBlur { .. }) {
                        break;
                    }
                }
            }
            cur = plan.get(p).and_then(|l| l.parent);
        }
    }

    #[inline]
    pub(crate) fn finish_descendant_only(&self, index: usize, target: &Target) -> bool {
        apply_nested_mip_outcome(
            &target.child_mip_degraded,
            &target.encode_sync,
            true,
            self.is_degraded(index),
        )
    }

    #[inline]
    pub(crate) fn invalidate_sfb_if_degraded(&self, fx: &Layers, index: usize) {
        if !self.is_degraded(index) {
            return;
        }
        if let Some(active) = fx.scroll_fade_blur.get(index) {
            for st in active.strips.iter().flatten().filter(|st| !st.skip_render) {
                st.src.encode_sync.invalidate();
            }
        }
    }

    pub(crate) fn finish_blur_atlas_depth(&mut self, fx: &Layers, depth: u16) {
        if self.flags.is_none() {
            return;
        }
        for page in fx.blur_atlas.active_pages() {
            if page.depth != depth || page.capture_mode == PageCaptureMode::Skip {
                continue;
            }
            let mut any = false;
            for tile in &page.tiles {
                if self.is_degraded(tile.layer_index) {
                    any = true;
                    self.mark_enclosing(&fx.plan, &fx.planner.dispositions, tile.layer_index);
                }
            }
            if any {
                page.encode_sync.invalidate();
            }
        }
    }
}

/// Returns `index`'s target when it must render this frame; otherwise propagates degradation to
/// enclosing targets if a skipped or cached target is reused without valid mip state.
#[inline]
pub(crate) fn render_target_or_note_reused<'a>(
    fx: &'a Layers,
    index: usize,
    disp: Disposition,
    mask: Option<&[bool]>,
    degraded: &mut MipDegradedSet,
) -> Option<&'a Target> {
    let target = fx.targets.get(index).and_then(Option::as_ref)?;
    if matches!(disp, Disposition::Render { .. })
        && mask.is_none_or(|m| m.get(index).copied().unwrap_or(false))
        && !target.skip_render
    {
        return Some(target);
    }
    if matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. })
        && !target_cache_ready(target)
    {
        degraded.mark_enclosing(&fx.plan, &fx.planner.dispositions, index);
    }
    None
}

/// Finalizes `target`'s mipmap and descendant-degradation state after encoding its pass.
pub(crate) fn finalize_layer_mip_encode(
    fx: &Layers,
    encoder: &mut rune_gpu::CommandEncoder,
    index: usize,
    target: &Target,
    want_mips: bool,
    degraded: &mut MipDegradedSet,
) -> bool {
    let own_ok = record_layer_mipmaps(fx, encoder, target, want_mips);
    let ok = apply_nested_mip_outcome(
        &target.child_mip_degraded,
        &target.encode_sync,
        own_ok,
        degraded.is_degraded(index),
    );
    if !ok {
        degraded.mark_enclosing(&fx.plan, &fx.planner.dispositions, index);
    }
    ok
}

#[inline]
pub(crate) fn record_target_sync(
    tracker: &EncodeTracker,
    sync: &Arc<TargetEncodeSync>,
    recorded: &mut SmallBuf<(Arc<TargetEncodeSync>, u64), 8>,
) {
    let seq = tracker.alloc_seq();
    sync.on_record(seq);
    recorded.push((Arc::clone(sync), seq));
}
