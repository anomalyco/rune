//! Controlled deterministic fixture replay contract (`rune replay`).
//!
//! Arbitrary live processes depend on wall clocks, random/timestamped IDs, network/IPC timing,
//! filesystem reads, thread scheduling, fonts, and GPU stalls that a captured event stream does
//! not reconstruct. Accordingly, [`run_fixture_replay`] is strictly **opt-in** for declared
//! fixtures implementing [`ReplayFixture`] and supplying **every** external effect explicitly via
//! [`ExternalEffects`].
//!
//! When any required external effect is omitted (`None` or empty clock), replay returns
//! [`ReplayOutcome::MissingExternalEffects`] rather than claiming deterministic replay.

use std::fmt;

use serde_json::{Map, Value, json};

use crate::el::{El, Tx};
use crate::rewind::capture::{
    CaptureIdTable, PrivacyPolicy, SemanticDivergence, SemanticSnapshot, first_semantic_divergence,
    snapshot_semantic_core,
};
use crate::runtime::{Cx, Env, Runtime};

/// Hard caps for deserialized replay plans to avoid unbounded allocations.
pub const MAX_REPLAY_STEPS: usize = 16_384;
pub const MAX_REPLAY_RESPONSES: usize = 4_096;
pub const MAX_REPLAY_ASSETS: usize = 4_096;
pub const REPLAY_SCHEMA_VERSION: u16 = 1;

/// External effect categories that every deterministic fixture replay must declare explicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MissingEffect {
    Clock,
    Seed,
    NetworkResponses,
    IpcResponses,
    Assets,
}

impl MissingEffect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Seed => "seed",
            Self::NetworkResponses => "network_responses",
            Self::IpcResponses => "ipc_responses",
            Self::Assets => "assets",
        }
    }
}

impl fmt::Display for MissingEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One deterministic synthetic network or IPC reply keyed by request identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntheticResponse {
    pub key: String,
    pub status: u16,
    pub body: Vec<u8>,
}

/// One declared asset with its expected BLAKE3 hex digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredAsset {
    pub id: String,
    pub blake3_hex: String,
}

/// Complete external effect bundle required by [`run_fixture_replay`].
///
/// An explicit `Some(Vec::new())` declares "this fixture performs zero calls of this category".
/// `None` means the effect was not supplied and causes [`ReplayOutcome::MissingExternalEffects`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExternalEffects {
    /// Per-step positive/non-negative finite frame deltas in seconds (must match `steps.len()`).
    pub clock_dt_s: Option<Vec<f64>>,
    /// Deterministic PRNG seed.
    pub seed: Option<u64>,
    /// Ordered synthetic network responses.
    pub network_responses: Option<Vec<SyntheticResponse>>,
    /// Ordered synthetic IPC responses.
    pub ipc_responses: Option<Vec<SyntheticResponse>>,
    /// Declared static asset digest manifest.
    pub assets: Option<Vec<DeclaredAsset>>,
}

impl ExternalEffects {
    /// Creates an explicit zero-I/O effect bundle for pure clock + seed fixtures.
    pub fn pure_with_clock(seed: u64, clock_dt_s: Vec<f64>) -> Self {
        Self {
            clock_dt_s: Some(clock_dt_s),
            seed: Some(seed),
            network_responses: Some(Vec::new()),
            ipc_responses: Some(Vec::new()),
            assets: Some(Vec::new()),
        }
    }

    /// Validates that every required external effect category is explicitly supplied.
    pub fn validate_presence(&self) -> Result<(), Vec<MissingEffect>> {
        let mut missing = Vec::new();
        if self.clock_dt_s.is_none() {
            missing.push(MissingEffect::Clock);
        }
        if self.seed.is_none() {
            missing.push(MissingEffect::Seed);
        }
        if self.network_responses.is_none() {
            missing.push(MissingEffect::NetworkResponses);
        }
        if self.ipc_responses.is_none() {
            missing.push(MissingEffect::IpcResponses);
        }
        if self.assets.is_none() {
            missing.push(MissingEffect::Assets);
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        }
    }
}

/// Error returned when a fixture attempts an external effect not present in [`ExternalEffects`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndeclaredEffect {
    pub category: &'static str,
    pub key: String,
}

impl fmt::Display for UndeclaredEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "undeclared {} effect requested for key {:?}",
            self.category, self.key
        )
    }
}

impl std::error::Error for UndeclaredEffect {}

/// Deterministic effect provider supplied to [`ReplayFixture`] callbacks.
///
/// Uses a SplitMix64 generator seeded exclusively from [`ExternalEffects::seed`].
pub struct EffectProvider<'a> {
    seed: u64,
    rng_state: u64,
    now_s: f64,
    network: &'a [SyntheticResponse],
    network_used: Vec<bool>,
    ipc: &'a [SyntheticResponse],
    ipc_used: Vec<bool>,
    assets: &'a [DeclaredAsset],
}

impl<'a> EffectProvider<'a> {
    fn new(
        seed: u64,
        network: &'a [SyntheticResponse],
        ipc: &'a [SyntheticResponse],
        assets: &'a [DeclaredAsset],
    ) -> Self {
        Self {
            seed,
            rng_state: seed,
            now_s: 0.0,
            network,
            network_used: vec![false; network.len()],
            ipc,
            ipc_used: vec![false; ipc.len()],
            assets,
        }
    }

    /// Returns the declared seed.
    #[inline]
    pub const fn seed(&self) -> u64 {
        self.seed
    }

    /// Returns the current deterministic virtual clock in seconds.
    #[inline]
    pub const fn now_s(&self) -> f64 {
        self.now_s
    }

    /// Draws the next deterministic `u64` (SplitMix64) without touching OS entropy.
    pub fn next_u64(&mut self) -> u64 {
        self.rng_state = self.rng_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Consumes the next unused synthetic network response matching `key`.
    pub fn network(&mut self, key: &str) -> Result<&'a SyntheticResponse, UndeclaredEffect> {
        for (idx, resp) in self.network.iter().enumerate() {
            if !self.network_used[idx] && resp.key == key {
                self.network_used[idx] = true;
                return Ok(resp);
            }
        }
        Err(UndeclaredEffect {
            category: "network",
            key: key.to_owned(),
        })
    }

    /// Consumes the next unused synthetic IPC response matching `key`.
    pub fn ipc(&mut self, key: &str) -> Result<&'a SyntheticResponse, UndeclaredEffect> {
        for (idx, resp) in self.ipc.iter().enumerate() {
            if !self.ipc_used[idx] && resp.key == key {
                self.ipc_used[idx] = true;
                return Ok(resp);
            }
        }
        Err(UndeclaredEffect {
            category: "ipc",
            key: key.to_owned(),
        })
    }

    /// Looks up the expected BLAKE3 hex digest for a declared asset `id`.
    pub fn asset_digest(&self, id: &str) -> Result<&'a str, UndeclaredEffect> {
        self.assets
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.blake3_hex.as_str())
            .ok_or_else(|| UndeclaredEffect {
                category: "asset",
                key: id.to_owned(),
            })
    }
}

/// One step inside a [`ReplayPlan`].
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayStep {
    /// Symbolic fixture action tag (e.g. `"tick"`, `"select_tab"`, `"load_reply"`).
    pub tag: String,
    /// Optional non-sensitive structured step arguments interpreted by the fixture.
    pub params: Value,
}

impl ReplayStep {
    pub fn tick() -> Self {
        Self {
            tag: "tick".into(),
            params: Value::Null,
        }
    }

    pub fn tagged(tag: impl Into<String>, params: Value) -> Self {
        Self {
            tag: tag.into(),
            params,
        }
    }
}

/// Serializable fixture replay plan pairing declared [`ExternalEffects`], scripted steps, and
/// expected allowlisted semantic snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayPlan {
    pub schema_version: u16,
    pub fixture_id: String,
    pub expected_build_id: Option<String>,
    pub effects: ExternalEffects,
    pub steps: Vec<ReplayStep>,
    /// Expected allowlisted semantic tree snapshot after each step in `steps`.
    pub expected_revisions: Vec<SemanticSnapshot>,
}

/// Explicit opt-in contract for fixtures supporting deterministic semantic replay.
pub trait ReplayFixture {
    type State: 'static;

    /// Stable identifier matching [`ReplayPlan::fixture_id`].
    fn id(&self) -> &str;

    /// Optional build/commit identifier for mismatch diagnostics.
    fn build_id(&self) -> Option<&str> {
        None
    }

    /// Logical viewport dimensions in points.
    fn viewport(&self) -> (f32, f32);

    /// Fixed view environment (scale and system color scheme).
    fn env(&self) -> Env;

    /// Builds initial state solely from `effects`.
    fn init(&self, effects: &mut EffectProvider<'_>) -> Result<Self::State, UndeclaredEffect>;

    /// Renders the element tree for `state`.
    fn view(state: &Self::State, cx: &mut Cx<Self::State>) -> El;

    /// Applies one scripted step using only deterministic `effects`.
    fn apply_step(
        &self,
        step_index: usize,
        step: &ReplayStep,
        state: &mut Self::State,
        tx: &mut Tx,
        effects: &mut EffectProvider<'_>,
    ) -> Result<(), UndeclaredEffect>;
}

/// Outcome of executing [`run_fixture_replay`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplayOutcome {
    /// Every step matched its expected allowlisted semantic snapshot identically.
    ///
    /// Note: semantic match does not guarantee GPU queue timing, OS scheduler stalls, or
    /// hardware-specific pixel identity.
    Matched {
        steps_executed: usize,
        revisions_checked: usize,
        final_revision: u64,
        build_note: Option<String>,
    },
    /// First step whose allowlisted semantic tree diverged from the baseline.
    Diverged {
        step_index: usize,
        actual_revision: u64,
        expected_revision: u64,
        first_diff: SemanticDivergence,
        build_note: Option<String>,
    },
    /// One or more required external effects were omitted; replay was refused explicitly.
    MissingExternalEffects {
        missing: Vec<MissingEffect>,
        message: String,
    },
    /// The fixture requested a network/IPC reply or asset not present in `ExternalEffects`.
    UndeclaredEffectAccessed {
        step_index: Option<usize>,
        effect: UndeclaredEffect,
    },
    /// Plan metadata failed structural validation (fixture mismatch, non-finite dt, count mismatch).
    InvalidPlan { reason: String },
}

fn missing_effects_outcome(missing: Vec<MissingEffect>) -> ReplayOutcome {
    let mut message = String::with_capacity(256);
    message.push_str("deterministic replay unavailable: missing declared external effects [");
    for (i, effect) in missing.iter().enumerate() {
        if i > 0 {
            message.push_str(", ");
        }
        message.push_str(effect.as_str());
    }
    message.push_str(
        "]. Arbitrary live apps cannot be replayed without supplying explicit clock, seed, \
         network_responses, ipc_responses, and assets in the fixture plan.",
    );
    ReplayOutcome::MissingExternalEffects { missing, message }
}

fn validate_clock(dts: &[f64], step_count: usize) -> Result<(), ReplayOutcome> {
    if dts.len() != step_count {
        return Err(ReplayOutcome::InvalidPlan {
            reason: format!(
                "clock_dt_s length ({}) must equal steps length ({step_count})",
                dts.len()
            ),
        });
    }
    if step_count > MAX_REPLAY_STEPS {
        return Err(ReplayOutcome::InvalidPlan {
            reason: format!("steps length ({step_count}) exceeds limit ({MAX_REPLAY_STEPS})"),
        });
    }
    for (idx, &dt) in dts.iter().enumerate() {
        if !dt.is_finite() || dt < 0.0 {
            return Err(ReplayOutcome::InvalidPlan {
                reason: format!("clock_dt_s[{idx}] must be finite and non-negative, got {dt}"),
            });
        }
    }
    Ok(())
}

/// Runs `fixture` with declared `effects` and `steps` to produce a deterministic [`ReplayPlan`]
/// populated with allowlisted [`SemanticSnapshot`] baselines.
pub fn record_fixture_baseline<F: ReplayFixture>(
    fixture: &F,
    effects: ExternalEffects,
    steps: Vec<ReplayStep>,
    policy: &PrivacyPolicy,
) -> Result<ReplayPlan, ReplayOutcome> {
    if let Err(missing) = effects.validate_presence() {
        return Err(missing_effects_outcome(missing));
    }
    let Some(dts) = effects.clock_dt_s.as_deref() else {
        return Err(missing_effects_outcome(vec![MissingEffect::Clock]));
    };
    let Some(seed) = effects.seed else {
        return Err(missing_effects_outcome(vec![MissingEffect::Seed]));
    };
    let Some(net) = effects.network_responses.as_deref() else {
        return Err(missing_effects_outcome(vec![
            MissingEffect::NetworkResponses,
        ]));
    };
    let Some(ipc) = effects.ipc_responses.as_deref() else {
        return Err(missing_effects_outcome(vec![MissingEffect::IpcResponses]));
    };
    let Some(assets) = effects.assets.as_deref() else {
        return Err(missing_effects_outcome(vec![MissingEffect::Assets]));
    };
    validate_clock(dts, steps.len())?;

    let mut provider = EffectProvider::new(seed, net, ipc, assets);
    let state =
        fixture
            .init(&mut provider)
            .map_err(|effect| ReplayOutcome::UndeclaredEffectAccessed {
                step_index: None,
                effect,
            })?;
    let mut rt = Runtime::new(state, F::view, fixture.viewport(), fixture.env());
    rt.frame(0.0);

    let mut ids = CaptureIdTable::default();
    let mut expected_revisions = Vec::with_capacity(steps.len());

    for (idx, (step, &dt)) in steps.iter().zip(dts.iter()).enumerate() {
        provider.now_s += dt;
        let mut step_err: Option<UndeclaredEffect> = None;
        rt.update(|st, tx| {
            if let Err(err) = fixture.apply_step(idx, step, st, tx, &mut provider) {
                step_err = Some(err);
            }
        });
        if let Some(effect) = step_err {
            return Err(ReplayOutcome::UndeclaredEffectAccessed {
                step_index: Some(idx),
                effect,
            });
        }
        rt.frame(dt);
        let (snap, _, _, _) = snapshot_semantic_core(rt.core(), &mut ids, policy);
        expected_revisions.push(snap);
    }

    Ok(ReplayPlan {
        schema_version: REPLAY_SCHEMA_VERSION,
        fixture_id: fixture.id().to_owned(),
        expected_build_id: fixture.build_id().map(str::to_owned),
        effects,
        steps,
        expected_revisions,
    })
}

/// Replays `plan` against `fixture` and reports either [`ReplayOutcome::Matched`] or the earliest
/// divergent semantic tree revision ([`ReplayOutcome::Diverged`]).
pub fn run_fixture_replay<F: ReplayFixture>(
    fixture: &F,
    plan: &ReplayPlan,
    policy: &PrivacyPolicy,
) -> ReplayOutcome {
    if plan.schema_version != REPLAY_SCHEMA_VERSION {
        return ReplayOutcome::InvalidPlan {
            reason: format!(
                "unsupported replay schema version {} (supported: {REPLAY_SCHEMA_VERSION})",
                plan.schema_version
            ),
        };
    }
    if plan.fixture_id != fixture.id() {
        return ReplayOutcome::InvalidPlan {
            reason: format!(
                "fixture id mismatch: plan targets {:?}, got {:?}",
                plan.fixture_id,
                fixture.id()
            ),
        };
    }
    if let Err(missing) = plan.effects.validate_presence() {
        return missing_effects_outcome(missing);
    }
    let Some(dts) = plan.effects.clock_dt_s.as_deref() else {
        return missing_effects_outcome(vec![MissingEffect::Clock]);
    };
    let Some(seed) = plan.effects.seed else {
        return missing_effects_outcome(vec![MissingEffect::Seed]);
    };
    let Some(net) = plan.effects.network_responses.as_deref() else {
        return missing_effects_outcome(vec![MissingEffect::NetworkResponses]);
    };
    let Some(ipc) = plan.effects.ipc_responses.as_deref() else {
        return missing_effects_outcome(vec![MissingEffect::IpcResponses]);
    };
    let Some(assets) = plan.effects.assets.as_deref() else {
        return missing_effects_outcome(vec![MissingEffect::Assets]);
    };
    if let Err(outcome) = validate_clock(dts, plan.steps.len()) {
        return outcome;
    }
    if plan.expected_revisions.len() != plan.steps.len() {
        return ReplayOutcome::InvalidPlan {
            reason: format!(
                "expected_revisions length ({}) must equal steps length ({})",
                plan.expected_revisions.len(),
                plan.steps.len()
            ),
        };
    }

    let build_note = match (plan.expected_build_id.as_deref(), fixture.build_id()) {
        (Some(exp), Some(act)) if exp != act => {
            Some(format!("build_id differs: plan={exp:?}, fixture={act:?}"))
        }
        _ => None,
    };

    let mut provider = EffectProvider::new(seed, net, ipc, assets);
    let state = match fixture.init(&mut provider) {
        Ok(s) => s,
        Err(effect) => {
            return ReplayOutcome::UndeclaredEffectAccessed {
                step_index: None,
                effect,
            };
        }
    };
    let mut rt = Runtime::new(state, F::view, fixture.viewport(), fixture.env());
    rt.frame(0.0);

    let mut ids = CaptureIdTable::default();
    let mut final_revision = rt.core().commit_generation();

    for (idx, ((step, &dt), expected)) in plan
        .steps
        .iter()
        .zip(dts.iter())
        .zip(plan.expected_revisions.iter())
        .enumerate()
    {
        provider.now_s += dt;
        let mut step_err: Option<UndeclaredEffect> = None;
        rt.update(|st, tx| {
            if let Err(err) = fixture.apply_step(idx, step, st, tx, &mut provider) {
                step_err = Some(err);
            }
        });
        if let Some(effect) = step_err {
            return ReplayOutcome::UndeclaredEffectAccessed {
                step_index: Some(idx),
                effect,
            };
        }
        rt.frame(dt);
        let (actual, _, _, _) = snapshot_semantic_core(rt.core(), &mut ids, policy);
        final_revision = actual.revision;
        if let Some(diff) = first_semantic_divergence(expected, &actual) {
            return ReplayOutcome::Diverged {
                step_index: idx,
                actual_revision: actual.revision,
                expected_revision: expected.revision,
                first_diff: diff,
                build_note,
            };
        }
    }

    ReplayOutcome::Matched {
        steps_executed: plan.steps.len(),
        revisions_checked: plan.expected_revisions.len(),
        final_revision,
        build_note,
    }
}

impl ReplayPlan {
    /// Serializes this replay plan to a JSON [`Value`] compatible with `rune replay`.
    pub fn to_json(&self) -> Value {
        let mut eff = Map::new();
        if let Some(dts) = &self.effects.clock_dt_s {
            eff.insert("clock_dt_s".into(), json!(dts));
        }
        if let Some(seed) = self.effects.seed {
            eff.insert("seed".into(), json!(seed));
        }
        if let Some(net) = &self.effects.network_responses {
            eff.insert(
                "network_responses".into(),
                json!(
                    net.iter()
                        .map(|r| json!({
                            "key": r.key,
                            "status": r.status,
                            "body": r.body,
                        }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        if let Some(ipc) = &self.effects.ipc_responses {
            eff.insert(
                "ipc_responses".into(),
                json!(
                    ipc.iter()
                        .map(|r| json!({
                            "key": r.key,
                            "status": r.status,
                            "body": r.body,
                        }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        if let Some(assets) = &self.effects.assets {
            eff.insert(
                "assets".into(),
                json!(
                    assets
                        .iter()
                        .map(|a| json!({
                            "id": a.id,
                            "blake3": a.blake3_hex,
                        }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        json!({
            "schemaVersion": self.schema_version,
            "fixtureId": self.fixture_id,
            "expectedBuildId": self.expected_build_id,
            "effects": Value::Object(eff),
            "steps": self.steps.iter().map(|s| json!({
                "tag": s.tag,
                "params": s.params,
            })).collect::<Vec<_>>(),
            "expectedRevisions": self.expected_revisions.iter().map(super::capture::semantic_snapshot_json).collect::<Vec<_>>(),
        })
    }
}

#[cfg(test)]
#[path = "replay_tests.rs"]
mod tests;
