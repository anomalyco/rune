use std::path::PathBuf;

use crate::CliError;

use super::interactive::load_interactive_dir;
use super::io::{
    LoadedSide, acquire_head, ensure_safe_out_dir, load_side_from_dir, read_action_script,
};
use super::{
    ActionStep, ByteBudget, InteractiveInput, MAX_TOTAL_BUNDLE_BYTES, PreviewArgs, RenderedBundle,
    assemble_bundle, print_build_summary, run_verify, validate_inputs, write_bundle,
};

/// Explicit CLI execution pipeline stages for `rune preview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineStage {
    ValidatingInput,
    AcquiringHead,
    AcquiringBaseline,
    LoadingActions,
    LoadingInteractive,
    BuildingBundle,
    WritingBundle { out_dir: PathBuf },
    Complete { out_dir: PathBuf },
    Failed { message: String },
}

/// Optional stages declared by the parsed CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelinePlan {
    pub has_baseline: bool,
    pub has_script: bool,
    pub has_interactive: bool,
}

/// Events advancing [`step_pipeline`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineEvent {
    InputValidated,
    HeadAcquired,
    BaselineAcquired,
    ActionsLoaded,
    InteractiveLoaded,
    BundleBuilt { out_dir: PathBuf },
    BundleWritten,
    Fail(String),
}

/// Side effect returned by [`step_pipeline`] for the caller to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineEffect {
    AcquireHead,
    AcquireBaseline,
    LoadActions,
    LoadInteractive,
    BuildBundle,
    WriteBundle(PathBuf),
    EmitSummary(PathBuf),
    Abort(String),
}

/// Pure transition function driving the `rune preview` CLI pipeline.
pub fn step_pipeline(
    stage: &mut PipelineStage,
    plan: PipelinePlan,
    event: PipelineEvent,
) -> Option<PipelineEffect> {
    if let PipelineEvent::Fail(message) = event {
        *stage = PipelineStage::Failed {
            message: message.clone(),
        };
        return Some(PipelineEffect::Abort(message));
    }

    match (&*stage, event) {
        (PipelineStage::ValidatingInput, PipelineEvent::InputValidated) => {
            *stage = PipelineStage::AcquiringHead;
            Some(PipelineEffect::AcquireHead)
        }
        (PipelineStage::AcquiringHead, PipelineEvent::HeadAcquired) => {
            enter_next_stage(stage, plan, 0)
        }
        (PipelineStage::AcquiringBaseline, PipelineEvent::BaselineAcquired) => {
            enter_next_stage(stage, plan, 1)
        }
        (PipelineStage::LoadingActions, PipelineEvent::ActionsLoaded) => {
            enter_next_stage(stage, plan, 2)
        }
        (PipelineStage::LoadingInteractive, PipelineEvent::InteractiveLoaded) => {
            enter_next_stage(stage, plan, 3)
        }
        (PipelineStage::BuildingBundle, PipelineEvent::BundleBuilt { out_dir }) => {
            *stage = PipelineStage::WritingBundle {
                out_dir: out_dir.clone(),
            };
            Some(PipelineEffect::WriteBundle(out_dir))
        }
        (PipelineStage::WritingBundle { out_dir }, PipelineEvent::BundleWritten) => {
            let done = out_dir.clone();
            *stage = PipelineStage::Complete {
                out_dir: done.clone(),
            };
            Some(PipelineEffect::EmitSummary(done))
        }
        _ => None,
    }
}

/// Enters the first planned optional stage (baseline, actions, interactive) at or after index
/// `from`, falling back to [`PipelineStage::BuildingBundle`].
fn enter_next_stage(
    stage: &mut PipelineStage,
    plan: PipelinePlan,
    from: usize,
) -> Option<PipelineEffect> {
    use PipelineEffect as E;
    use PipelineStage as S;
    let planned = [plan.has_baseline, plan.has_script, plan.has_interactive];
    let (next, effect) = match (from..planned.len()).find(|&i| planned[i]) {
        Some(0) => (S::AcquiringBaseline, E::AcquireBaseline),
        Some(1) => (S::LoadingActions, E::LoadActions),
        Some(_) => (S::LoadingInteractive, E::LoadInteractive),
        None => (S::BuildingBundle, E::BuildBundle),
    };
    *stage = next;
    Some(effect)
}

#[cold]
#[inline(never)]
fn missing(what: &str) -> CliError {
    CliError::new(format!("internal pipeline error: missing {what}"))
}

/// Executes `rune preview`.
pub fn run(args: &PreviewArgs) -> Result<(), CliError> {
    if let Some(bundle_dir) = &args.verify {
        return run_verify(bundle_dir, args.json);
    }

    let story = args
        .story
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            CliError::usage(
                "`rune preview` requires --story <name> (or --verify <bundle-dir>). Run `rune help preview` for usage.",
            )
        })?
        .to_owned();

    let plan = PipelinePlan {
        has_baseline: args.baseline.is_some(),
        has_script: args.script.is_some(),
        has_interactive: args.interactive.is_some(),
    };
    let mut stage = PipelineStage::ValidatingInput;

    let validated = validate_inputs(&story, args)?;
    let mut effect = step_pipeline(&mut stage, plan, PipelineEvent::InputValidated);

    let mut read_budget = ByteBudget::new(MAX_TOTAL_BUNDLE_BYTES);
    let mut head_side: Option<LoadedSide> = None;
    let mut base_side: Option<LoadedSide> = None;
    let mut actions: Vec<ActionStep> = Vec::new();
    let mut interactive: Option<InteractiveInput> = None;
    let mut rendered: Option<RenderedBundle> = None;

    while let Some(next) = effect {
        let event = match next {
            PipelineEffect::AcquireHead => {
                acquire_head(&validated, args, &mut read_budget).map(|loaded| {
                    head_side = Some(loaded);
                    PipelineEvent::HeadAcquired
                })
            }
            PipelineEffect::AcquireBaseline => {
                let Some(base_dir) = args.baseline.as_deref() else {
                    return Err(missing("baseline dir"));
                };
                let widths = head_side
                    .as_ref()
                    .map(|s| s.viewports.keys().copied().collect::<Vec<_>>())
                    .unwrap_or_else(|| validated.widths.clone());
                let height = validated.height_px;
                load_side_from_dir(base_dir, &widths, height, "baseline", &mut read_budget).map(
                    |loaded| {
                        base_side = Some(loaded);
                        PipelineEvent::BaselineAcquired
                    },
                )
            }
            PipelineEffect::LoadActions => {
                let Some(script_path) = args.script.as_deref() else {
                    return Err(missing("script path"));
                };
                read_action_script(script_path).map(|steps| {
                    actions = steps;
                    PipelineEvent::ActionsLoaded
                })
            }
            PipelineEffect::LoadInteractive => {
                let Some(inter_dir) = args.interactive.as_deref() else {
                    return Err(missing("interactive dir"));
                };
                let (jspi, webgpu, webgl2) = (args.requires_jspi, !args.no_webgpu, args.webgl2);
                load_interactive_dir(inter_dir, jspi, webgpu, webgl2, &mut read_budget).map(
                    |loaded| {
                        interactive = Some(loaded);
                        PipelineEvent::InteractiveLoaded
                    },
                )
            }
            PipelineEffect::BuildBundle => {
                let Some(head) = head_side.take() else {
                    return Err(missing("head capture"));
                };
                let (base, steps) = (base_side.take(), actions.clone());
                assemble_bundle(&validated, args, head, base, steps, interactive.take()).map(
                    |bundle| {
                        rendered = Some(bundle);
                        let out_dir = validated.out_dir.clone();
                        PipelineEvent::BundleBuilt { out_dir }
                    },
                )
            }
            PipelineEffect::WriteBundle(out_dir) => {
                let Some(bundle) = rendered.as_ref() else {
                    return Err(missing("rendered bundle"));
                };
                ensure_safe_out_dir(&out_dir, args.force)
                    .and_then(|()| write_bundle(&out_dir, bundle).map_err(CliError::new))
                    .map(|()| PipelineEvent::BundleWritten)
            }
            PipelineEffect::EmitSummary(out_dir) => {
                if let Some(bundle) = rendered.as_ref() {
                    print_build_summary(&out_dir, &bundle.manifest, args.json)?;
                }
                return Ok(());
            }
            PipelineEffect::Abort(message) => return Err(CliError::new(message)),
        };
        let event = event.unwrap_or_else(|err| PipelineEvent::Fail(err.message));
        effect = step_pipeline(&mut stage, plan, event);
    }

    Ok(())
}
