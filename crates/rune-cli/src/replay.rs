//! Offline fixture replay manifest validator and first-divergent-revision checker (`rune replay`).
//!
//! Refuses to promise deterministic replay when any required external effect category (`clock_dt_s`,
//! `seed`, `network_responses`, `ipc_responses`, `assets`) is absent from the fixture plan.

use std::fs;

use serde_json::{Value, json};

use crate::CliError;
use crate::args::ReplayArgs;
use crate::capture::{MAX_DECODE_BYTES, SemanticDiff, first_semantic_diff, read_file};

/// Exit code returned when a replay plan omits one or more required external effects.
pub const EXIT_MISSING_EFFECTS: i32 = 3;
/// Exit code returned when replayed semantic revisions diverge from the baseline.
pub const EXIT_DIVERGED: i32 = 4;

const REQUIRED_EFFECTS: &[&str] = &[
    "clock_dt_s",
    "seed",
    "network_responses",
    "ipc_responses",
    "assets",
];

/// Outcome of validating a fixture replay plan and comparing its expected/actual revisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanCheckOutcome {
    MissingExternalEffects(Vec<String>),
    ValidatedNoActual {
        steps: usize,
    },
    Matched {
        revisions_checked: usize,
    },
    Diverged {
        step_index: usize,
        diff: SemanticDiff,
    },
}

/// Checks that `plan` declares every required external effect and compares expected vs actual
/// semantic revisions when provided.
pub fn evaluate_plan(
    plan: &Value,
    expected_override: Option<&Value>,
    actual_override: Option<&Value>,
) -> Result<PlanCheckOutcome, String> {
    let effects = plan.get("effects").and_then(Value::as_object);
    let mut missing = Vec::new();
    for &key in REQUIRED_EFFECTS {
        let present = effects
            .and_then(|m| m.get(key))
            .is_some_and(|v| !v.is_null());
        if !present {
            missing.push(key.to_owned());
        }
    }
    if !missing.is_empty() {
        return Ok(PlanCheckOutcome::MissingExternalEffects(missing));
    }

    let steps = plan["steps"]
        .as_array()
        .ok_or_else(|| "replay plan requires a \"steps\" array".to_owned())?;
    let clock = plan["effects"]["clock_dt_s"].as_array().ok_or_else(|| {
        "effects.clock_dt_s must be an array of finite non-negative seconds".to_owned()
    })?;
    if clock.len() != steps.len() {
        return Err(format!(
            "effects.clock_dt_s length ({}) must equal steps length ({})",
            clock.len(),
            steps.len()
        ));
    }
    for (idx, v) in clock.iter().enumerate() {
        if !v.as_f64().is_some_and(|d| d.is_finite() && d >= 0.0) {
            return Err(format!(
                "effects.clock_dt_s[{idx}] must be finite and non-negative"
            ));
        }
    }

    if let (Some(exp_snap), Some(act_snap)) = (expected_override, actual_override) {
        return match first_semantic_diff(exp_snap, act_snap) {
            Some(diff) => Ok(PlanCheckOutcome::Diverged {
                step_index: 0,
                diff,
            }),
            None => Ok(PlanCheckOutcome::Matched {
                revisions_checked: 1,
            }),
        };
    }

    if let (Some(exp_list), Some(act_list)) = (
        plan["expectedRevisions"].as_array(),
        plan["actualRevisions"].as_array(),
    ) {
        let count = exp_list.len().min(act_list.len());
        for (idx, (exp_item, act_item)) in exp_list.iter().zip(act_list.iter()).enumerate() {
            if let Some(diff) = first_semantic_diff(exp_item, act_item) {
                return Ok(PlanCheckOutcome::Diverged {
                    step_index: idx,
                    diff,
                });
            }
        }
        if exp_list.len() != act_list.len() {
            return Err(format!(
                "expectedRevisions length ({}) differs from actualRevisions length ({})",
                exp_list.len(),
                act_list.len()
            ));
        }
        return Ok(PlanCheckOutcome::Matched {
            revisions_checked: count,
        });
    }

    Ok(PlanCheckOutcome::ValidatedNoActual { steps: steps.len() })
}

/// Runs `rune replay`.
pub fn run(opts: &ReplayArgs) -> Result<(), CliError> {
    let meta = fs::metadata(&opts.plan)
        .map_err(|e| CliError::new(format!("failed to stat {}: {e}", opts.plan.display())))?;
    if meta.len() > MAX_DECODE_BYTES as u64 {
        return Err(CliError::new(format!(
            "{} exceeds safety limit of {MAX_DECODE_BYTES} bytes",
            opts.plan.display()
        )));
    }
    let raw = fs::read_to_string(&opts.plan)
        .map_err(|e| CliError::new(format!("failed to read {}: {e}", opts.plan.display())))?;
    let plan: Value = serde_json::from_str(&raw)
        .map_err(|e| CliError::new(format!("{}: invalid JSON: {e}", opts.plan.display())))?;

    let exp_cap = opts.expected.as_deref().map(read_file).transpose()?;
    let act_cap = opts.actual.as_deref().map(read_file).transpose()?;

    let outcome = evaluate_plan(
        &plan,
        exp_cap.as_ref().map(|c| &c.payload["semantic"]),
        act_cap.as_ref().map(|c| &c.payload["semantic"]),
    )
    .map_err(CliError::new)?;

    match outcome {
        PlanCheckOutcome::MissingExternalEffects(missing) => {
            let msg = format!(
                "deterministic replay unavailable: missing declared external effects [{}]. \
                 Arbitrary live apps cannot be replayed without supplying explicit clock_dt_s, \
                 seed, network_responses, ipc_responses, and assets.",
                missing.join(", ")
            );
            if opts.json {
                let text = serde_json::to_string_pretty(&json!({
                    "status": "missing_external_effects",
                    "missing": missing,
                    "message": msg,
                }))
                .map_err(|e| CliError::new(e.to_string()))?;
                println!("{text}");
                Err(CliError::with_code("", EXIT_MISSING_EFFECTS))
            } else {
                Err(CliError::with_code(msg, EXIT_MISSING_EFFECTS))
            }
        }
        PlanCheckOutcome::ValidatedNoActual { steps } => {
            if opts.json {
                let text = serde_json::to_string_pretty(&json!({
                    "status": "effects_complete",
                    "steps": steps,
                    "note": "Pass --expected and --actual .runecap files (or embed actualRevisions) to compare semantic revisions.",
                }))
                .map_err(|e| CliError::new(e.to_string()))?;
                println!("{text}");
            } else {
                println!(
                    "Replay plan effects complete ({steps} steps). Pass --expected and --actual .runecap files (or execute via rune::rewind::replay::run_fixture_replay) to compare semantic revisions."
                );
            }
            Ok(())
        }
        PlanCheckOutcome::Matched { revisions_checked } => {
            if opts.json {
                let text = serde_json::to_string_pretty(&json!({
                    "status": "matched",
                    "revisionsChecked": revisions_checked,
                }))
                .map_err(|e| CliError::new(e.to_string()))?;
                println!("{text}");
            } else {
                println!(
                    "MATCHED: all {revisions_checked} semantic revision(s) matched the declared fixture baseline."
                );
            }
            Ok(())
        }
        PlanCheckOutcome::Diverged { step_index, diff } => {
            if opts.json {
                let text = serde_json::to_string_pretty(&json!({
                    "status": "diverged",
                    "stepIndex": step_index,
                    "divergence": diff.to_json(),
                }))
                .map_err(|e| CliError::new(e.to_string()))?;
                println!("{text}");
                Err(CliError::with_code("", EXIT_DIVERGED))
            } else {
                Err(CliError::with_code(
                    format!(
                        "DIVERGED at step {step_index} (expected rev {}, actual rev {}): {}",
                        diff.expected_revision, diff.actual_revision, diff.detail
                    ),
                    EXIT_DIVERGED,
                ))
            }
        }
    }
}
