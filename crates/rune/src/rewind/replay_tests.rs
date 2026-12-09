use serde_json::json;

use super::*;
use crate::el::{El, Tx};
use crate::rewind::capture::PrivacyPolicy;
use crate::runtime::{Cx, Env};

struct CounterFixture {
    bug_at_step: Option<usize>,
    fetch_undeclared: bool,
    build: &'static str,
}

struct CounterState {
    count: u32,
    banner: bool,
    offset_y: f32,
}

impl ReplayFixture for CounterFixture {
    type State = CounterState;

    fn id(&self) -> &str {
        "counter-fixture"
    }

    fn build_id(&self) -> Option<&str> {
        Some(self.build)
    }

    fn viewport(&self) -> (f32, f32) {
        (240.0, 160.0)
    }

    fn env(&self) -> Env {
        Env::new(false, 1.0)
    }

    fn init(&self, effects: &mut EffectProvider<'_>) -> Result<Self::State, UndeclaredEffect> {
        let _ = effects.asset_digest("icon.svg")?;
        let jitter = (effects.next_u64() % 4) as f32;
        Ok(CounterState {
            count: 0,
            banner: false,
            offset_y: jitter,
        })
    }

    fn view(state: &Self::State, _: &mut Cx<Self::State>) -> El {
        let mut root = crate::col()
            .trace_name("fixture_root")
            .size(240.0, 160.0)
            .child(
                crate::el()
                    .trace_name("counter_box")
                    .absolute(8.0, state.offset_y + (state.count as f32) * 10.0)
                    .size(60.0, 20.0),
            );
        if state.banner {
            root = root.child(crate::el().trace_name("status_banner").size(100.0, 18.0));
        }
        root
    }

    fn apply_step(
        &self,
        step_index: usize,
        step: &ReplayStep,
        state: &mut Self::State,
        tx: &mut Tx,
        effects: &mut EffectProvider<'_>,
    ) -> Result<(), UndeclaredEffect> {
        if self.fetch_undeclared && step_index == 1 {
            let _ = effects.network("GET /undeclared")?;
        }
        match step.tag.as_str() {
            "inc" => {
                state.count += 1;
                if self.bug_at_step == Some(step_index) {
                    state.offset_y += 42.0;
                }
                tx.instant();
            }
            "load_banner" => {
                let resp = effects.network("GET /status")?;
                state.banner = resp.status == 200;
                tx.instant();
            }
            "ipc_ping" => {
                let _ = effects.ipc("ping")?;
            }
            _ => {}
        }
        Ok(())
    }
}

fn full_effects() -> ExternalEffects {
    ExternalEffects {
        clock_dt_s: Some(vec![1.0 / 60.0, 1.0 / 60.0, 1.0 / 60.0, 1.0 / 60.0]),
        seed: Some(0xC0FF_EE01),
        network_responses: Some(vec![SyntheticResponse {
            key: "GET /status".into(),
            status: 200,
            body: b"ok".to_vec(),
        }]),
        ipc_responses: Some(vec![SyntheticResponse {
            key: "ping".into(),
            status: 0,
            body: b"pong".to_vec(),
        }]),
        assets: Some(vec![DeclaredAsset {
            id: "icon.svg".into(),
            blake3_hex: "0000".into(),
        }]),
    }
}

fn sample_steps() -> Vec<ReplayStep> {
    vec![
        ReplayStep::tagged("inc", Value::Null),
        ReplayStep::tagged("load_banner", json!({})),
        ReplayStep::tagged("inc", Value::Null),
        ReplayStep::tagged("ipc_ping", Value::Null),
    ]
}

#[test]
fn replay_matches_identical_fixture_and_reports_first_divergent_revision() {
    let good = CounterFixture {
        bug_at_step: None,
        fetch_undeclared: false,
        build: "build-a",
    };
    let plan = record_fixture_baseline(
        &good,
        full_effects(),
        sample_steps(),
        &PrivacyPolicy::Strict,
    )
    .expect("baseline");
    assert_eq!(plan.expected_revisions.len(), 4);

    // JSON export includes all declared effect keys and expected revisions.
    let exported = plan.to_json();
    assert_eq!(exported["fixtureId"], "counter-fixture");
    assert_eq!(exported["expectedRevisions"].as_array().unwrap().len(), 4);

    // Identical fixture matches every step deterministically.
    let matched = run_fixture_replay(&good, &plan, &PrivacyPolicy::Strict);
    assert!(matches!(
        matched,
        ReplayOutcome::Matched {
            steps_executed: 4,
            revisions_checked: 4,
            build_note: None,
            ..
        }
    ));

    // Regressed fixture diverging at step 2 stops at step 2 and reports the exact node/field.
    let buggy = CounterFixture {
        bug_at_step: Some(2),
        fetch_undeclared: false,
        build: "build-b",
    };
    match run_fixture_replay(&buggy, &plan, &PrivacyPolicy::Strict) {
        ReplayOutcome::Diverged {
            step_index,
            first_diff,
            build_note,
            ..
        } => {
            assert_eq!(step_index, 2, "must pinpoint the first divergent step");
            assert_eq!(first_diff.kind, "updated");
            assert_eq!(first_diff.static_name.as_deref(), Some("counter_box"));
            assert!(first_diff.changed_fields.iter().any(|f| f == "rect"));
            assert!(
                build_note
                    .as_deref()
                    .is_some_and(|n| n.contains("build-a") && n.contains("build-b"))
            );
        }
        other => panic!("expected Diverged at step 2, got {other:?}"),
    }
}

#[test]
fn replay_explicitly_refuses_when_external_effects_are_missing() {
    let fixture = CounterFixture {
        bug_at_step: None,
        fetch_undeclared: false,
        build: "build-a",
    };
    let incomplete = ReplayPlan {
        schema_version: REPLAY_SCHEMA_VERSION,
        fixture_id: "counter-fixture".into(),
        expected_build_id: None,
        effects: ExternalEffects {
            clock_dt_s: Some(vec![0.016]),
            seed: None,
            network_responses: None,
            ipc_responses: Some(vec![]),
            assets: None,
        },
        steps: vec![ReplayStep::tick()],
        expected_revisions: vec![SemanticSnapshot::default()],
    };
    match run_fixture_replay(&fixture, &incomplete, &PrivacyPolicy::Strict) {
        ReplayOutcome::MissingExternalEffects { missing, message } => {
            assert_eq!(
                missing,
                vec![
                    MissingEffect::Seed,
                    MissingEffect::NetworkResponses,
                    MissingEffect::Assets
                ]
            );
            assert!(message.contains("missing declared external effects"));
            assert!(message.contains("Arbitrary live apps cannot be replayed"));
        }
        other => panic!("expected MissingExternalEffects, got {other:?}"),
    }
}

#[test]
fn replay_reports_undeclared_effect_access() {
    let good = CounterFixture {
        bug_at_step: None,
        fetch_undeclared: false,
        build: "build-a",
    };
    let plan = record_fixture_baseline(
        &good,
        full_effects(),
        sample_steps(),
        &PrivacyPolicy::Strict,
    )
    .expect("baseline");
    let sneaky = CounterFixture {
        bug_at_step: None,
        fetch_undeclared: true,
        build: "build-a",
    };
    match run_fixture_replay(&sneaky, &plan, &PrivacyPolicy::Strict) {
        ReplayOutcome::UndeclaredEffectAccessed { step_index, effect } => {
            assert_eq!(step_index, Some(1));
            assert_eq!(effect.category, "network");
            assert_eq!(effect.key, "GET /undeclared");
        }
        other => panic!("expected UndeclaredEffectAccessed, got {other:?}"),
    }
}
