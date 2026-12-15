//! Lit-canvas inputs: flattened layer opacity, base/text run planning and the passes that record them.

use rune::render::Instance;

use super::gpu::{HDR, Res, pass, pass_merge, pass_ts};

/// Applies flattened `KIND_LAYER` opacity to `ins` without corrupting non-colour `border` payloads
/// (Windfoil outline glyphs store their GPU outline record metadata in `border`, wrapped images
/// store their placed rect in `border`, and layer headers store rotation/pivot in `border`).
pub(super) fn apply_opacity(ins: &Instance, opacity: f32) -> Instance {
    let mut out = *ins;
    out.scale_opacity(opacity);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LitRunKind {
    Base,
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LitRun {
    pub(super) kind: LitRunKind,
    pub(super) start: u32,
    pub(super) end: u32,
}

pub(super) fn push_lit_run(runs: &mut Vec<LitRun>, kind: LitRunKind, index: u32) {
    if let Some(last) = runs.last_mut()
        && last.kind == kind
        && last.end == index
    {
        last.end = index + 1;
    } else {
        runs.push(LitRun { kind, start: index, end: index + 1 });
    }
}

/// Returns `(first_text_run, last_base_run)` when any non-glyph lit run follows a glyph run,
/// meaning separate base/text rasterization would invert painter order.
pub(super) fn interleaved_lit_bounds(runs: &[LitRun]) -> Option<(usize, usize)> {
    let first_text = runs.iter().position(|r| r.kind == LitRunKind::Text)?;
    let last_base = runs.iter().rposition(|r| r.kind == LitRunKind::Base)?;
    (first_text < last_base).then_some((first_text, last_base))
}

pub(super) struct LitPlan<'a> {
    pub(super) start: u32,
    pub(super) runs: &'a [LitRun],
    pub(super) clear: [f32; 4],
}

pub(super) fn record_lit_inputs(
    enc: &mut rune_gpu::CommandEncoder,
    ui: &rune::render::Renderer,
    res: &Res,
    plan: LitPlan<'_>,
    first_ts: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
) {
    let Some((first_text, last_base)) = interleaved_lit_bounds(plan.runs) else {
        {
            let mut p = pass_ts(enc, &res.base.view, Some(plan.clear), first_ts);
            for run in plan.runs.iter().filter(|r| r.kind == LitRunKind::Base) {
                ui.draw_range(&mut p, HDR, plan.start + run.start..plan.start + run.end);
            }
        }
        {
            let mut p = pass(enc, &res.text.view, Some([0.0; 4]));
            for run in plan.runs.iter().filter(|r| r.kind == LitRunKind::Text) {
                ui.draw_range(&mut p, HDR, plan.start + run.start..plan.start + run.end);
            }
        }
        return;
    };

    {
        let mut p = pass_ts(enc, &res.base_vis.view, Some(plan.clear), first_ts);
        for run in &plan.runs[..first_text] {
            debug_assert_eq!(run.kind, LitRunKind::Base);
            ui.draw_range(&mut p, HDR, plan.start + run.start..plan.start + run.end);
        }
    }
    drop(pass(enc, &res.text.view, Some([0.0; 4])));

    for (idx, run) in plan.runs.iter().enumerate().skip(first_text) {
        let range = plan.start + run.start..plan.start + run.end;
        if idx > last_base {
            // Trailing text after the final non-glyph run scales base_vis by (1 - a) in both rgb
            // and alpha, leaving base_vis.rgb / base_vis.a unchanged.
            debug_assert_eq!(run.kind, LitRunKind::Text);
            let mut p = pass(enc, &res.text.view, None);
            ui.draw_range(&mut p, HDR, range);
            continue;
        }
        {
            let mut p = pass(enc, &res.run.view, Some([0.0; 4]));
            ui.draw_range(&mut p, HDR, range);
        }
        let (add, erase) = match run.kind {
            LitRunKind::Base => (&res.base_vis.view, &res.text.view),
            LitRunKind::Text => (&res.text.view, &res.base_vis.view),
        };
        let mut p = pass_merge(enc, add, erase);
        p.set_pipeline(&res.merge.pipeline);
        p.set_bind_group(0, &res.merge_bg, &[]);
        p.draw(0..3, 0..1);
    }

    let mut p = pass(enc, &res.base.view, Some([0.0; 4]));
    p.set_pipeline(&res.unpremul.pipeline);
    p.set_bind_group(0, &res.unpremul_bg, &[]);
    p.draw(0..3, 0..1);
}
