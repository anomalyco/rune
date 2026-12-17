//! Opt-in witness groups, exemptions, content-ownership invariants, reveal predicates, seam/port
//! watches, and scripted action completion contracts stored on a [`super::Recording`].

use rune_json::{Value, json};

use super::Recording;
use super::codec::{dec_f32, dec_range, enc_f32, enc_range};

/// Named anchor witness checked by `anchor-break` and `lost-visible-anchor`.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorWitness {
    pub label: String,
    pub selector: String,
    pub viewport: Option<String>,
    pub frames: Option<(usize, usize)>,
}

impl AnchorWitness {
    pub fn new(label: impl Into<String>, selector: impl Into<String>) -> Self {
        Self { label: label.into(), selector: selector.into(), viewport: None, frames: None }
    }
    pub fn in_viewport(mut self, viewport: impl Into<String>) -> Self {
        self.viewport = Some(viewport.into());
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Scoped exemption for a deliberate cut or scripted jump on a witnessed anchor.
#[derive(Clone, Debug, PartialEq)]
pub struct AnchorExemption {
    pub viewport: String,
    pub event: String,
    pub frames: (usize, usize),
    pub expected_dy: Option<f32>,
}

impl AnchorExemption {
    pub fn new(
        viewport: impl Into<String>,
        event: impl Into<String>,
        frames: (usize, usize),
        expected_dy: Option<f32>,
    ) -> Self {
        Self { viewport: viewport.into(), event: event.into(), frames, expected_dy }
    }
}

/// Fold witness checked by `fold-sweep`, `sticky-impact`, and `finish-snap`.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldWitness {
    pub container: String,
    pub header: Option<String>,
    pub row_selector: String,
    pub min_body_pt: f32,
    pub check_sticky_impact: bool,
    pub frames: Option<(usize, usize)>,
}

impl FoldWitness {
    pub fn new(container: impl Into<String>, row_selector: impl Into<String>) -> Self {
        Self {
            container: container.into(),
            header: None,
            row_selector: row_selector.into(),
            min_body_pt: 16.0,
            check_sticky_impact: true,
            frames: None,
        }
    }
    pub fn with_header(mut self, header: impl Into<String>) -> Self {
        self.header = Some(header.into());
        self
    }
    pub fn min_body_pt(mut self, min_body_pt: f32) -> Self {
        self.min_body_pt = min_body_pt;
        self
    }
    pub fn check_sticky_impact(mut self, enabled: bool) -> Self {
        self.check_sticky_impact = enabled;
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Scroll viewport & scrollbar thumb witness checked by `viewport-phase` and `thumb-phase`.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewportWitness {
    pub viewport: String,
    pub thumb: Option<String>,
    pub track: Option<String>,
    pub min_thumb_pt: f32,
    pub clear_border_pt: f32,
    pub snap_device_pixels: bool,
    pub frames: Option<(usize, usize)>,
}

impl ViewportWitness {
    pub fn new(viewport: impl Into<String>) -> Self {
        Self {
            viewport: viewport.into(),
            thumb: None,
            track: None,
            min_thumb_pt: 24.0,
            clear_border_pt: 0.0,
            snap_device_pixels: false,
            frames: None,
        }
    }
    pub fn with_thumb(mut self, track: impl Into<String>, thumb: impl Into<String>) -> Self {
        self.track = Some(track.into());
        self.thumb = Some(thumb.into());
        self
    }
    pub fn min_thumb_pt(mut self, min_pt: f32) -> Self {
        self.min_thumb_pt = min_pt;
        self
    }
    pub fn clear_border_pt(mut self, border_pt: f32) -> Self {
        self.clear_border_pt = border_pt;
        self
    }
    pub fn snap_device_pixels(mut self, snap: bool) -> Self {
        self.snap_device_pixels = snap;
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Opacity, clip-continuity, and exit-monotonicity witness (`alpha-kick`, `ink-gap`, `exit-resurrection`).
#[derive(Clone, Debug, PartialEq)]
pub struct AlphaWitness {
    pub selector: String,
    pub frames: Option<(usize, usize)>,
}

impl AlphaWitness {
    pub fn new(selector: impl Into<String>) -> Self {
        Self { selector: selector.into(), frames: None }
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Content-ownership invariant checked by `exclusive-ink`. See [`Self::continuous()`] for handoffs.
#[derive(Clone, Debug, PartialEq)]
pub struct ExclusiveInkSpec {
    pub token: String,
    pub owners: Vec<String>,
    pub allow_coincident_crossfade: bool,
    pub continuous: bool,
    pub legible_alpha: f32,
    pub promised_destination: Option<(usize, String)>,
    pub frames: Option<(usize, usize)>,
}

impl ExclusiveInkSpec {
    pub fn new<I, S>(token: impl Into<String>, owners: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            token: token.into(),
            owners: owners.into_iter().map(Into::into).collect(),
            allow_coincident_crossfade: false,
            continuous: false,
            legible_alpha: 0.05,
            promised_destination: None,
            frames: None,
        }
    }
    pub fn allow_coincident_crossfade(mut self, allow: bool) -> Self {
        self.allow_coincident_crossfade = allow;
        self
    }
    /// Follow one visible anchor across owner changes. Reports frames without
    /// visible ink between owners (`ink-gap`) and jumps at the swap (`handoff-jump`).
    /// Scope the selectors to one logical item, e.g.
    /// `ExclusiveInkSpec::new("row 7", ["row-7/title"]).continuous().during(10, 30)`.
    /// A suffix can match both branches; list both selectors if the suffix changes.
    /// The token labels findings; matching never searches for equal text elsewhere.
    pub fn continuous(mut self) -> Self {
        self.continuous = true;
        self
    }
    pub fn legible_alpha(mut self, alpha: f32) -> Self {
        self.legible_alpha = alpha;
        self
    }
    pub fn promise_destination(mut self, frame: usize, selector: impl Into<String>) -> Self {
        self.promised_destination = Some((frame, selector.into()));
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Prerequisite condition for [`RevealGateSpec`] (`premature-reveal`).
#[derive(Clone, Debug, PartialEq)]
pub enum RevealPredicate {
    Retired { selector: String, max_op: f32 },
    AtRest { selector: String, tol_pt: f32 },
}

/// Dependent reveal contract checked by `premature-reveal`.
#[derive(Clone, Debug, PartialEq)]
pub struct RevealGateSpec {
    pub dependent: String,
    pub alpha_floor: f32,
    pub predicates: Vec<RevealPredicate>,
    pub frames: Option<(usize, usize)>,
}

impl RevealGateSpec {
    pub fn new(dependent: impl Into<String>, predicates: Vec<RevealPredicate>) -> Self {
        Self { dependent: dependent.into(), alpha_floor: 0.02, predicates, frames: None }
    }
    pub fn alpha_floor(mut self, floor: f32) -> Self {
        self.alpha_floor = floor;
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Graph/diagram connector port coincidence contract checked by `detached-edge`.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgePortSpec {
    pub edge: String,
    pub from_node: String,
    pub to_node: String,
    pub max_gap_px: f32,
    pub frames: Option<(usize, usize)>,
}

impl EdgePortSpec {
    pub fn new(edge: impl Into<String>, from_node: impl Into<String>, to_node: impl Into<String>) -> Self {
        Self { edge: edge.into(), from_node: from_node.into(), to_node: to_node.into(), max_gap_px: 1.0, frames: None }
    }
    pub fn max_gap_px(mut self, px: f32) -> Self {
        self.max_gap_px = px;
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Retained wrap / block-promotion seam witness checked by `raster-seam`.
#[derive(Clone, Debug, PartialEq)]
pub struct RasterSeamSpec {
    pub selector: String,
    pub line_drop_pt: f32,
    pub max_luma_step: f32,
    pub frames: Option<(usize, usize)>,
}

impl RasterSeamSpec {
    pub fn new(selector: impl Into<String>) -> Self {
        Self { selector: selector.into(), line_drop_pt: 12.0, max_luma_step: 32.0 / 255.0, frames: None }
    }
    pub fn line_drop_pt(mut self, pt: f32) -> Self {
        self.line_drop_pt = pt;
        self
    }
    pub fn max_luma_step(mut self, step: f32) -> Self {
        self.max_luma_step = step;
        self
    }
    pub fn during(mut self, start_frame: usize, end_frame: usize) -> Self {
        self.frames = Some((start_frame, end_frame));
        self
    }
}

/// Expected presented transition following a scripted press/input, checked by `missing-effect`.
#[derive(Clone, Debug, PartialEq)]
pub enum ExpectedEffect {
    GeometryDelta { selector: String, min_delta_pt: f32 },
    ClipDelta { selector: String, min_delta_pt: f32 },
    PresenceChange { selector: String, mounted: bool },
    OpacityDelta { selector: String, min_delta: f32 },
    AnyPresentedChange { selector: String },
}

/// Scripted action completion contract checked by `missing-effect`.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionContract {
    pub action: String,
    pub at_frame: usize,
    pub within_frames: usize,
    pub effect: ExpectedEffect,
}

impl ActionContract {
    pub fn new(action: impl Into<String>, at_frame: usize, within_frames: usize, effect: ExpectedEffect) -> Self {
        Self { action: action.into(), at_frame, within_frames, effect }
    }
}

/// All opt-in witness groups and declarative contracts attached to a [`super::Recording`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WitnessSet {
    pub anchors: Vec<AnchorWitness>,
    pub anchor_exemptions: Vec<AnchorExemption>,
    pub folds: Vec<FoldWitness>,
    pub viewports: Vec<ViewportWitness>,
    pub alphas: Vec<AlphaWitness>,
    pub exclusive_ink: Vec<ExclusiveInkSpec>,
    pub reveal_gates: Vec<RevealGateSpec>,
    pub edge_ports: Vec<EdgePortSpec>,
    pub raster_seams: Vec<RasterSeamSpec>,
    pub actions: Vec<ActionContract>,
    pub finish_snap_all: bool,
}

impl Recording {
    pub fn watch_anchor(&mut self, witness: AnchorWitness) -> &mut Self {
        self.witnesses.anchors.push(witness);
        self
    }
    pub fn watch_anchor_group(&mut self, viewport: Option<&str>, pairs: &[(&str, &str)]) -> &mut Self {
        for &(label, selector) in pairs {
            let mut w = AnchorWitness::new(label, selector);
            if let Some(vp) = viewport {
                w = w.in_viewport(vp);
            }
            self.witnesses.anchors.push(w);
        }
        self
    }
    pub fn exempt_anchor(&mut self, exemption: AnchorExemption) -> &mut Self {
        self.witnesses.anchor_exemptions.push(exemption);
        self
    }
    pub fn watch_fold(&mut self, fold: FoldWitness) -> &mut Self {
        self.witnesses.folds.push(fold);
        self
    }
    pub fn watch_viewport(&mut self, vp: ViewportWitness) -> &mut Self {
        self.witnesses.viewports.push(vp);
        self
    }
    pub fn watch_alpha(&mut self, alpha: AlphaWitness) -> &mut Self {
        self.witnesses.alphas.push(alpha);
        self
    }
    pub fn declare_exclusive_ink(&mut self, spec: ExclusiveInkSpec) -> &mut Self {
        self.witnesses.exclusive_ink.push(spec);
        self
    }
    pub fn require_reveal_after(&mut self, spec: RevealGateSpec) -> &mut Self {
        self.witnesses.reveal_gates.push(spec);
        self
    }
    pub fn watch_edge_ports(&mut self, spec: EdgePortSpec) -> &mut Self {
        self.witnesses.edge_ports.push(spec);
        self
    }
    pub fn watch_raster_seam(&mut self, spec: RasterSeamSpec) -> &mut Self {
        self.witnesses.raster_seams.push(spec);
        self
    }
    pub fn expect_action(&mut self, contract: ActionContract) -> &mut Self {
        self.witnesses.actions.push(contract);
        self
    }
    pub fn mark_semantic_end(&mut self) -> &mut Self {
        self.semantic_end = Some(self.frames);
        self
    }
    pub fn require_frame_budget(&mut self, budget_ms: f32) -> &mut Self {
        self.frame_budget_ms = Some(budget_ms);
        self
    }
}

fn matches_exact_or_suffix(haystack: &str, selector: &str) -> bool {
    let sel = selector.trim_start_matches('/');
    !sel.is_empty()
        && haystack.ends_with(sel)
        && (haystack.len() == sel.len()
            || haystack.as_bytes()[haystack.len() - sel.len() - 1] == b'/')
}

#[doc(hidden)] pub fn matches_selector(track_path: &str, semantic_id: &str, selector: &str) -> bool {
    if selector.is_empty() {
        return true;
    }
    let clean = track_path.trim_end_matches(" (leaving)");
    clean == selector
        || semantic_id == selector
        || matches_exact_or_suffix(clean, selector)
        || (!semantic_id.is_empty() && matches_exact_or_suffix(semantic_id, selector))
}

#[inline]
#[doc(hidden)] pub fn in_frame_range(k: usize, range: Option<(usize, usize)>) -> bool {
    range.is_none_or(|(a, b)| k >= a && k <= b)
}

#[doc(hidden)] pub fn enc_witnesses(w: &WitnessSet) -> Value {
    json!({
        "finish_snap_all": w.finish_snap_all,
        "anchors": w.anchors.iter().map(|a| json!({
            "label": &a.label, "selector": &a.selector, "viewport": a.viewport.as_deref(), "frames": enc_range(a.frames),
        })).collect::<Vec<_>>(),
        "anchor_exemptions": w.anchor_exemptions.iter().map(|e| json!({
            "viewport": &e.viewport, "event": &e.event, "frames": [e.frames.0, e.frames.1],
            "expected_dy": e.expected_dy.map(enc_f32),
        })).collect::<Vec<_>>(),
        "folds": w.folds.iter().map(|f| json!({
            "container": &f.container, "header": f.header.as_deref(), "row_selector": &f.row_selector,
            "min_body_pt": enc_f32(f.min_body_pt), "check_sticky_impact": f.check_sticky_impact,
            "frames": enc_range(f.frames),
        })).collect::<Vec<_>>(),
        "viewports": w.viewports.iter().map(|vp| json!({
            "viewport": &vp.viewport, "thumb": vp.thumb.as_deref(), "track": vp.track.as_deref(),
            "min_thumb_pt": enc_f32(vp.min_thumb_pt), "clear_border_pt": enc_f32(vp.clear_border_pt),
            "snap_device_pixels": vp.snap_device_pixels,
            "frames": enc_range(vp.frames),
        })).collect::<Vec<_>>(),
        "alphas": w.alphas.iter().map(|a| json!({
            "selector": &a.selector, "frames": enc_range(a.frames),
        })).collect::<Vec<_>>(),
        "exclusive_ink": w.exclusive_ink.iter().map(|x| json!({
            "token": &x.token, "owners": &x.owners, "allow_coincident_crossfade": x.allow_coincident_crossfade,
            "continuous": x.continuous,
            "legible_alpha": enc_f32(x.legible_alpha),
            "promised_destination": x.promised_destination.as_ref().map(|(k, s)| json!([k, s])),
            "frames": enc_range(x.frames),
        })).collect::<Vec<_>>(),
        "reveal_gates": w.reveal_gates.iter().map(|g| json!({
            "dependent": &g.dependent, "alpha_floor": enc_f32(g.alpha_floor), "frames": enc_range(g.frames),
            "predicates": g.predicates.iter().map(|p| match p {
                RevealPredicate::Retired { selector, max_op } => json!({"kind": "retired", "selector": selector, "max_op": enc_f32(*max_op)}),
                RevealPredicate::AtRest { selector, tol_pt } => json!({"kind": "at_rest", "selector": selector, "tol_pt": enc_f32(*tol_pt)}),
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "edge_ports": w.edge_ports.iter().map(|e| json!({
            "edge": &e.edge, "from_node": &e.from_node, "to_node": &e.to_node,
            "max_gap_px": enc_f32(e.max_gap_px), "frames": enc_range(e.frames),
        })).collect::<Vec<_>>(),
        "raster_seams": w.raster_seams.iter().map(|s| json!({
            "selector": &s.selector, "line_drop_pt": enc_f32(s.line_drop_pt),
            "max_luma_step": enc_f32(s.max_luma_step), "frames": enc_range(s.frames),
        })).collect::<Vec<_>>(),
        "actions": w.actions.iter().map(|a| {
            let eff = match &a.effect {
                ExpectedEffect::GeometryDelta { selector, min_delta_pt } => json!({"kind": "geometry", "selector": selector, "min": enc_f32(*min_delta_pt)}),
                ExpectedEffect::ClipDelta { selector, min_delta_pt } => json!({"kind": "clip", "selector": selector, "min": enc_f32(*min_delta_pt)}),
                ExpectedEffect::PresenceChange { selector, mounted } => json!({"kind": "presence", "selector": selector, "mounted": mounted}),
                ExpectedEffect::OpacityDelta { selector, min_delta } => json!({"kind": "opacity", "selector": selector, "min": enc_f32(*min_delta)}),
                ExpectedEffect::AnyPresentedChange { selector } => json!({"kind": "any", "selector": selector}),
            };
            json!({ "action": &a.action, "at_frame": a.at_frame, "within_frames": a.within_frames, "effect": eff })
        }).collect::<Vec<_>>(),
    })
}

#[doc(hidden)] pub fn dec_witnesses(v: &Value) -> Result<WitnessSet, String> {
    if v.is_null() {
        return Ok(WitnessSet::default());
    }
    let mut w = WitnessSet {
        finish_snap_all: v.get("finish_snap_all").and_then(Value::as_bool).unwrap_or(false),
        ..WitnessSet::default()
    };
    let req_str = |x: &Value, k: &str| x[k].as_str().ok_or_else(|| format!("missing {k}")).map(str::to_owned);
    if let Some(arr) = v.get("anchors").and_then(Value::as_array) {
        for x in arr {
            w.anchors.push(AnchorWitness {
                label: req_str(x, "label")?,
                selector: req_str(x, "selector")?,
                viewport: x["viewport"].as_str().map(str::to_owned),
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("anchor_exemptions").and_then(Value::as_array) {
        for x in arr {
            let frames = dec_range(&x["frames"])?.ok_or("exemption frames")?;
            let expected_dy = if x["expected_dy"].is_null() { None } else { Some(dec_f32(&x["expected_dy"])?) };
            w.anchor_exemptions.push(AnchorExemption {
                viewport: req_str(x, "viewport")?,
                event: req_str(x, "event")?,
                frames,
                expected_dy,
            });
        }
    }
    if let Some(arr) = v.get("folds").and_then(Value::as_array) {
        for x in arr {
            w.folds.push(FoldWitness {
                container: req_str(x, "container")?,
                header: x["header"].as_str().map(str::to_owned),
                row_selector: req_str(x, "row_selector")?,
                min_body_pt: dec_f32(&x["min_body_pt"])?,
                check_sticky_impact: x["check_sticky_impact"].as_bool().unwrap_or(true),
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("viewports").and_then(Value::as_array) {
        for x in arr {
            w.viewports.push(ViewportWitness {
                viewport: req_str(x, "viewport")?,
                thumb: x["thumb"].as_str().map(str::to_owned),
                track: x["track"].as_str().map(str::to_owned),
                min_thumb_pt: dec_f32(&x["min_thumb_pt"])?,
                clear_border_pt: x.get("clear_border_pt").map_or(Ok(0.0), dec_f32)?,
                snap_device_pixels: x["snap_device_pixels"].as_bool().unwrap_or(false),
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("alphas").and_then(Value::as_array) {
        for x in arr {
            w.alphas.push(AlphaWitness { selector: req_str(x, "selector")?, frames: dec_range(&x["frames"])? });
        }
    }
    if let Some(arr) = v.get("exclusive_ink").and_then(Value::as_array) {
        for x in arr {
            let owners = x["owners"]
                .as_array()
                .ok_or("owners")?
                .iter()
                .map(|s| s.as_str().ok_or_else(|| String::from("owner str")).map(str::to_owned))
                .collect::<Result<Vec<_>, _>>()?;
            let promised_destination = if x["promised_destination"].is_null() {
                None
            } else {
                let p = x["promised_destination"].as_array().ok_or("promised_destination")?;
                Some((
                    p.first().and_then(Value::as_u64).ok_or("pd.0")? as usize,
                    p.get(1).and_then(Value::as_str).ok_or("pd.1")?.to_owned(),
                ))
            };
            w.exclusive_ink.push(ExclusiveInkSpec {
                token: req_str(x, "token")?,
                owners,
                allow_coincident_crossfade: x["allow_coincident_crossfade"].as_bool().unwrap_or(false),
                continuous: x["continuous"].as_bool().unwrap_or(false),
                legible_alpha: dec_f32(&x["legible_alpha"])?,
                promised_destination,
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("reveal_gates").and_then(Value::as_array) {
        for x in arr {
            let mut predicates = Vec::new();
            for p in x["predicates"].as_array().ok_or("predicates")? {
                let selector = req_str(p, "selector")?;
                match p["kind"].as_str() {
                    Some("retired") => predicates.push(RevealPredicate::Retired { selector, max_op: dec_f32(&p["max_op"])? }),
                    Some("at_rest") => predicates.push(RevealPredicate::AtRest { selector, tol_pt: dec_f32(&p["tol_pt"])? }),
                    other => return Err(format!("unknown reveal predicate {other:?}")),
                }
            }
            w.reveal_gates.push(RevealGateSpec {
                dependent: req_str(x, "dependent")?,
                alpha_floor: dec_f32(&x["alpha_floor"])?,
                predicates,
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("edge_ports").and_then(Value::as_array) {
        for x in arr {
            w.edge_ports.push(EdgePortSpec {
                edge: req_str(x, "edge")?,
                from_node: req_str(x, "from_node")?,
                to_node: req_str(x, "to_node")?,
                max_gap_px: dec_f32(&x["max_gap_px"])?,
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("raster_seams").and_then(Value::as_array) {
        for x in arr {
            w.raster_seams.push(RasterSeamSpec {
                selector: req_str(x, "selector")?,
                line_drop_pt: dec_f32(&x["line_drop_pt"])?,
                max_luma_step: dec_f32(&x["max_luma_step"])?,
                frames: dec_range(&x["frames"])?,
            });
        }
    }
    if let Some(arr) = v.get("actions").and_then(Value::as_array) {
        for x in arr {
            let e = &x["effect"];
            let selector = req_str(e, "selector")?;
            let effect = match e["kind"].as_str() {
                Some("geometry") => ExpectedEffect::GeometryDelta { selector, min_delta_pt: dec_f32(&e["min"])? },
                Some("clip") => ExpectedEffect::ClipDelta { selector, min_delta_pt: dec_f32(&e["min"])? },
                Some("presence") => ExpectedEffect::PresenceChange { selector, mounted: e["mounted"].as_bool().ok_or("mounted")? },
                Some("opacity") => ExpectedEffect::OpacityDelta { selector, min_delta: dec_f32(&e["min"])? },
                Some("any") => ExpectedEffect::AnyPresentedChange { selector },
                other => return Err(format!("unknown action effect {other:?}")),
            };
            w.actions.push(ActionContract {
                action: req_str(x, "action")?,
                at_frame: x["at_frame"].as_u64().ok_or("at_frame")? as usize,
                within_frames: x["within_frames"].as_u64().ok_or("within_frames")? as usize,
                effect,
            });
        }
    }
    Ok(w)
}
