//! Offline fixture replay plan validator and per-step semantic revision comparator (`rune replay`).
//!
//! Refuses to claim deterministic replay when any required external effect category (`clock_dt_s`,
//! `seed`, `network_responses`, `ipc_responses`, `assets`) is absent (`EXIT_MISSING_EFFECTS = 3`),
//! and refuses to exit green without actually comparing a complete per-step `actualRevisions`
//! stream against `expectedRevisions` (`EXIT_NO_ACTUAL_REVISIONS = 5`) unless `--validate-only` is
//! explicitly requested.

use std::fmt;
use std::io::{self, BufWriter};
use std::path::Path;

use rune_json::Value;

use crate::CliError;
use crate::args::{ReplayArgs, error_fmt};
use crate::capture::{MAX_DECODE_BYTES, SemanticDiff, first_semantic_diff, read_file_bounded};
use crate::json::{json, obj_remove, parse_slice, write_line};

/// Exit code returned when a replay plan omits one or more required external effects.
pub const EXIT_MISSING_EFFECTS: i32 = 3;
/// Exit code returned when replayed semantic revisions diverge from the baseline.
pub const EXIT_DIVERGED: i32 = 4;
/// Exit code returned when a plan is well-formed but no actual revision stream was supplied.
pub const EXIT_NO_ACTUAL_REVISIONS: i32 = 5;

const REQUIRED_EFFECTS: &[&str] = &[
    "clock_dt_s",
    "seed",
    "network_responses",
    "ipc_responses",
    "assets",
];

/// Outcome of validating a fixture replay plan and comparing its per-step semantic revisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanCheckOutcome {
    MissingExternalEffects(Vec<String>),
    NoActualRevisions {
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

/// Validates that `plan` declares every required external effect and compares every step's
/// `expectedRevisions[i]` against `actual_override` (or embedded `plan["actualRevisions"]`).
pub fn evaluate_plan(
    plan: &Value,
    actual_override: Option<&[Value]>,
) -> Result<PlanCheckOutcome, String> {
    if !plan.is_object() {
        return Err("replay plan root must be a JSON object".into());
    }
    let effects = plan.get("effects");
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

    let steps = plan
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| "replay plan requires a \"steps\" array".to_owned())?;
    let clock = effects
        .and_then(|m| m.get("clock_dt_s"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            "effects.clock_dt_s must be an array of finite non-negative seconds".to_owned()
        })?;
    if clock.len() != steps.len() {
        return Err(len_err("effects.clock_dt_s", clock.len(), "must equal", "steps", steps.len()));
    }
    for (idx, v) in clock.iter().enumerate() {
        if !v.as_f64().is_some_and(|d| d.is_finite() && d >= 0.0) {
            return Err(invalid(format_args!(
                "effects.clock_dt_s[{idx}] must be finite and non-negative"
            )));
        }
    }

    let actual_list = match actual_override {
        Some(slice) => Some(slice),
        None => match plan.get("actualRevisions") {
            None | Some(Value::Null) => None,
            Some(Value::Array(arr)) => Some(arr.as_slice()),
            Some(_) => {
                return Err("actualRevisions must be a JSON array of semantic snapshots".into());
            }
        },
    };

    let Some(actual) = actual_list else {
        return Ok(PlanCheckOutcome::NoActualRevisions { steps: steps.len() });
    };

    if steps.is_empty() {
        return Err("replay plan has zero steps; cannot claim semantic replay match".into());
    }
    let expected = plan
        .get("expectedRevisions")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            "replay plan requires an \"expectedRevisions\" array to compare against".to_owned()
        })?;
    if expected.len() != steps.len() {
        return Err(len_err("expectedRevisions", expected.len(), "must equal", "steps", steps.len()));
    }
    for (idx, (exp_item, act_item)) in expected.iter().zip(actual.iter()).enumerate() {
        if let Some(diff) = first_semantic_diff(exp_item, act_item) {
            return Ok(PlanCheckOutcome::Diverged {
                step_index: idx,
                diff,
            });
        }
    }
    if expected.len() != actual.len() {
        return Err(len_err(
            "expectedRevisions",
            expected.len(),
            "differs from",
            "actualRevisions",
            actual.len(),
        ));
    }
    Ok(PlanCheckOutcome::Matched {
        revisions_checked: expected.len(),
    })
}

/// `<lhs> length (<a>) <rel> <rhs> length (<b>)`, built off the plan-check success path.
#[cold]
#[inline(never)]
fn len_err(lhs: &str, a: usize, rel: &str, rhs: &str, b: usize) -> String {
    format!("{lhs} length ({a}) {rel} {rhs} length ({b})")
}

/// `label` is only formatted on the error paths, so the success path never renders the path.
fn parse_actual_revisions_file(raw: &[u8], label: &Path) -> Result<Vec<Value>, CliError> {
    let label = label.display();
    let mut val = parse_slice(raw)
        .map_err(|e| error_fmt(format_args!("{label}: invalid JSON: {e}")))?;
    match &mut val {
        Value::Array(arr) => Ok(std::mem::take(arr)),
        Value::Object(obj) => match obj_remove(obj, "revisions")
            .or_else(|| obj_remove(obj, "actualRevisions"))
            .as_mut()
        {
            Some(Value::Array(arr)) => Ok(std::mem::take(arr)),
            _ => Err(error_fmt(format_args!(
                "{label}: expected a JSON array or an object with a \"revisions\" array"
            ))),
        },
        _ => Err(error_fmt(format_args!(
            "{label}: expected a JSON array of semantic snapshots"
        ))),
    }
}

fn write_json_pretty_stdout(value: &Value) -> Result<(), CliError> {
    let stdout = io::stdout();
    write_line(BufWriter::new(stdout.lock()), value, true).map_err(|e| stdout_err(&e))
}

#[cold]
#[inline(never)]
fn stdout_err(e: &dyn fmt::Display) -> CliError {
    CliError::new(e.to_string())
}

/// Runs `rune replay`.
pub fn run(opts: &ReplayArgs) -> Result<(), CliError> {
    let raw = read_file_bounded(&opts.plan, MAX_DECODE_BYTES)?;
    let plan = parse_slice(&raw)
        .map_err(|e| error_fmt(format_args!("{}: invalid JSON: {e}", opts.plan.display())))?;

    let actual_buf = match &opts.actual_revisions {
        Some(path) => {
            let bytes = read_file_bounded(path, MAX_DECODE_BYTES)?;
            Some(parse_actual_revisions_file(&bytes, path)?)
        }
        None => None,
    };

    let outcome = evaluate_plan(&plan, actual_buf.as_deref()).map_err(CliError::new)?;

    match outcome {
        PlanCheckOutcome::MissingExternalEffects(missing) => {
            let msg = format!(
                "deterministic replay unavailable: missing declared external effects [{}]. \
                 Arbitrary live apps cannot be replayed without supplying explicit clock_dt_s, \
                 seed, network_responses, ipc_responses, and assets.",
                missing.join(", ")
            );
            if opts.json {
                write_json_pretty_stdout(&json!({
                    "status": "missing_external_effects",
                    "missing": missing,
                    "message": msg,
                }))?;
                Err(CliError::with_code("", EXIT_MISSING_EFFECTS))
            } else {
                Err(CliError::with_code(msg, EXIT_MISSING_EFFECTS))
            }
        }
        PlanCheckOutcome::NoActualRevisions { steps } => {
            if opts.validate_only {
                if opts.json {
                    write_json_pretty_stdout(&json!({
                        "status": "plan_valid_not_executed",
                        "steps": steps,
                        "revisionsChecked": 0,
                    }))?;
                } else {
                    println!(
                        "VALID PLAN ({steps} steps; --validate-only: no semantic revisions were executed or compared)."
                    );
                }
                return Ok(());
            }
            let msg = format!(
                "no actual revisions supplied for comparison ({steps} declared steps). \
                 Pass --actual-revisions <file.json> (or embed actualRevisions from rune::rewind::replay::run_fixture_replay), \
                 or pass --validate-only to check effect declarations alone."
            );
            if opts.json {
                write_json_pretty_stdout(&json!({
                    "status": "no_actual_revisions",
                    "steps": steps,
                    "message": msg,
                }))?;
                Err(CliError::with_code("", EXIT_NO_ACTUAL_REVISIONS))
            } else {
                Err(CliError::with_code(msg, EXIT_NO_ACTUAL_REVISIONS))
            }
        }
        PlanCheckOutcome::Matched { revisions_checked } => {
            if opts.json {
                write_json_pretty_stdout(&json!({
                    "status": "matched",
                    "revisionsChecked": revisions_checked,
                }))?;
            } else {
                println!(
                    "MATCHED: all {revisions_checked} semantic revision(s) matched the declared fixture baseline."
                );
            }
            Ok(())
        }
        PlanCheckOutcome::Diverged { step_index, diff } => {
            if opts.json {
                write_json_pretty_stdout(&json!({
                    "status": "diverged",
                    "stepIndex": step_index,
                    "divergence": diff.to_json(),
                }))?;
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

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
