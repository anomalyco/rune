#![forbid(unsafe_code)]

//! Structural, bounds, capability, path-safety, and canonical security validation for
//! [`PreviewManifest`].

use std::borrow::Cow;
use std::collections::BTreeSet;

use super::manifest::{
    FORMAT_ID, MAX_ACTIONS, MAX_ASSETS, MAX_NOTES, MAX_RECOMMENDED_HEADERS, MAX_SAMPLE_CHANGES,
    MAX_SINGLE_ASSET_BYTES, MAX_TEXT_FIELD_BYTES, MAX_TOTAL_BUNDLE_BYTES, MAX_VIEWPORTS,
    PreviewManifest, SCHEMA_VERSION, canonical_security_policy, is_safe_relative_asset_path,
    is_valid_blake3_hex,
};

impl PreviewManifest {
    /// Validates structural invariants, collection caps, size bounds, digest formatting, path
    /// safety, capability consistency, and canonical security policy fields.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT_ID {
            return Err(invalid(format_args!(
                "unsupported preview manifest format {:?}; expected {:?}",
                self.format, FORMAT_ID
            )));
        }
        if self.schema_version != SCHEMA_VERSION {
            return Err(invalid(format_args!(
                "unsupported preview manifest schema_version {}; expected {}",
                self.schema_version, SCHEMA_VERSION
            )));
        }
        check_non_empty_text("scenario.story", &self.scenario.story)?;
        check_non_empty_text("scenario.title", &self.scenario.title)?;
        check_opt_text("scenario.variant", self.scenario.variant.as_deref())?;
        check_non_empty_text("scenario.fixture_id", &self.scenario.fixture_id)?;
        check_non_empty_text("scenario.font_pack_id", &self.scenario.font_pack_id)?;
        check_non_empty_text("scenario.virtual_clock", &self.scenario.virtual_clock)?;
        check_opt_text(
            "scenario.git.baseline_rev",
            self.scenario.git.baseline_rev.as_deref(),
        )?;
        check_opt_text(
            "scenario.git.head_rev",
            self.scenario.git.head_rev.as_deref(),
        )?;
        check_opt_text(
            "scenario.git.baseline_ref",
            self.scenario.git.baseline_ref.as_deref(),
        )?;
        check_opt_text(
            "scenario.git.head_ref",
            self.scenario.git.head_ref.as_deref(),
        )?;
        if !(self.scenario.scale.is_finite()
            && self.scenario.scale > 0.0
            && self.scenario.scale <= 16.0)
        {
            return Err(invalid(format_args!(
                "scenario.scale must be finite and in (0, 16]; got {}",
                self.scenario.scale
            )));
        }
        if self.scenario.height_px == 0 {
            return Err("scenario.height_px must be greater than 0".to_owned());
        }
        if self.viewports.is_empty() || self.viewports.len() > MAX_VIEWPORTS {
            return Err(invalid(format_args!(
                "viewports length {} must be in 1..={MAX_VIEWPORTS}",
                self.viewports.len()
            )));
        }
        if self.viewport_widths.len() != self.viewports.len() {
            return Err("viewport_widths length must match viewports length".to_owned());
        }
        if self.actions.len() > MAX_ACTIONS {
            return Err(len_exceeds_max_err_cold("actions", self.actions.len(), MAX_ACTIONS));
        }
        for action in &self.actions {
            if !(action.t_secs.is_finite() && (0.0..=86_400.0).contains(&action.t_secs)) {
                return Err(invalid(format_args!(
                    "action {} has out-of-range timestamp {}",
                    action.index, action.t_secs
                )));
            }
            check_non_empty_text("action.kind", &action.kind)?;
            check_opt_text("action.target", action.target.as_deref())?;
            check_opt_text("action.detail", action.detail.as_deref())?;
        }
        if self.assets.len() > MAX_ASSETS {
            return Err(len_exceeds_max_err_cold("assets", self.assets.len(), MAX_ASSETS));
        }
        let mut asset_paths = BTreeSet::new();
        let mut asset_paths_lower = BTreeSet::new();
        let mut total_bytes: u64 = 0;
        for asset in &self.assets {
            if !is_safe_relative_asset_path(&asset.path) {
                return Err(invalid(format_args!("unsafe relative asset path {:?}", asset.path)));
            }
            if !asset_paths.insert(asset.path.as_str()) {
                return Err(invalid(format_args!("duplicate asset path {:?}", asset.path)));
            }
            // ASCII fast path: a path with no upper-case ASCII is its own lower-case key, so
            // it's borrowed; only mixed-case paths allocate their folded copy.
            let lower = if asset.path.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(asset.path.to_ascii_lowercase())
            } else {
                Cow::Borrowed(asset.path.as_str())
            };
            if !asset_paths_lower.insert(lower) {
                return Err(invalid(format_args!(
                    "case-colliding asset path {:?} is disallowed for cross-platform safety",
                    asset.path
                )));
            }
            if !is_valid_blake3_hex(&asset.blake3) {
                return Err(invalid(format_args!(
                    "asset {:?} has invalid blake3 digest {:?}",
                    asset.path, asset.blake3
                )));
            }
            if asset.bytes > MAX_SINGLE_ASSET_BYTES {
                return Err(invalid(format_args!(
                    "asset {:?} size {} exceeds single-asset limit {MAX_SINGLE_ASSET_BYTES}",
                    asset.path, asset.bytes
                )));
            }
            total_bytes = total_bytes
                .checked_add(asset.bytes)
                .ok_or_else(|| "total asset byte count overflowed u64".to_owned())?;
            if total_bytes > MAX_TOTAL_BUNDLE_BYTES {
                return Err(invalid(format_args!(
                    "total bundle asset size {total_bytes} exceeds limit {MAX_TOTAL_BUNDLE_BYTES}"
                )));
            }
            check_non_empty_text("asset.media_type", &asset.media_type)?;
        }

        require_asset(&asset_paths, "chrome_css", &self.chrome_css)?;
        let mut prev_w = 0u32;
        let mut baseline_vp_count = 0usize;
        for (idx, vp) in self.viewports.iter().enumerate() {
            if vp.width_px == 0 || vp.height_px == 0 {
                return Err(invalid(format_args!(
                    "viewport {idx} must have non-zero width and height"
                )));
            }
            if vp.width_px <= prev_w {
                return Err(invalid(format_args!(
                    "viewports must be strictly ascending and unique; saw {} after {prev_w}",
                    vp.width_px
                )));
            }
            if self.viewport_widths[idx] != vp.width_px {
                return Err(invalid(format_args!(
                    "viewport_widths[{idx}] ({}) does not match viewports[{idx}].width_px ({})",
                    self.viewport_widths[idx], vp.width_px
                )));
            }
            prev_w = vp.width_px;
            require_asset(&asset_paths, "viewport.head_html", &vp.head_html)?;
            require_asset(&asset_paths, "viewport.head_css", &vp.head_css)?;
            if let Some(p) = vp.head_still.as_deref() {
                require_asset(&asset_paths, "viewport.head_still", p)?;
            }
            if vp.baseline_html.is_some() != vp.baseline_css.is_some() {
                return Err(invalid(format_args!(
                    "viewport {} must set both baseline_html and baseline_css together",
                    vp.width_px
                )));
            }
            if let Some(p) = vp.baseline_html.as_deref() {
                require_asset(&asset_paths, "viewport.baseline_html", p)?;
                baseline_vp_count += 1;
            }
            if let Some(p) = vp.baseline_css.as_deref() {
                require_asset(&asset_paths, "viewport.baseline_css", p)?;
            }
            if let Some(p) = vp.baseline_still.as_deref() {
                require_asset(&asset_paths, "viewport.baseline_still", p)?;
            }
        }

        self.validate_diff(baseline_vp_count)?;
        self.validate_handoff_and_notes()?;
        self.validate_capabilities_and_interactive(&asset_paths)?;
        self.validate_security()?;
        Ok(())
    }

    fn validate_diff(&self, baseline_vp_count: usize) -> Result<(), String> {
        let expected_has_baseline = baseline_vp_count > 0;
        if self.diff.has_baseline != expected_has_baseline {
            return Err("diff.has_baseline must match presence of viewport baselines".to_owned());
        }
        let counted = self
            .diff
            .identical_viewports
            .checked_add(self.diff.changed_viewports)
            .ok_or_else(|| "diff viewport counter overflow".to_owned())?;
        if counted != baseline_vp_count {
            return Err(invalid(format_args!(
                "diff identical+changed ({counted}) must match baseline viewport count ({baseline_vp_count})"
            )));
        }
        if self.diff.viewports.len() != self.viewports.len() {
            return Err("diff.viewports length must match viewports length".to_owned());
        }
        for (idx, d) in self.diff.viewports.iter().enumerate() {
            if d.width_px != self.viewports[idx].width_px {
                return Err(invalid(format_args!(
                    "diff.viewports[{idx}].width_px ({}) does not match viewports[{idx}].width_px ({})",
                    d.width_px, self.viewports[idx].width_px
                )));
            }
            if d.sample_changes.len() > MAX_SAMPLE_CHANGES {
                return Err(invalid(format_args!(
                    "diff.viewports[{idx}].sample_changes length {} exceeds limit {MAX_SAMPLE_CHANGES}",
                    d.sample_changes.len()
                )));
            }
            for sample in &d.sample_changes {
                check_bounded_text("diff.sample_changes[]", sample)?;
            }
        }
        Ok(())
    }

    fn validate_handoff_and_notes(&self) -> Result<(), String> {
        if self.handoff.len() > MAX_VIEWPORTS {
            return Err(len_exceeds_max_err_cold("handoff", self.handoff.len(), MAX_VIEWPORTS));
        }
        for m in &self.handoff {
            if m.viewport_width_px == 0 {
                return Err("handoff measurement viewport_width_px must be > 0".to_owned());
            }
            check_non_empty_text("handoff.font_pack_id", &m.font_pack_id)?;
            check_bounded_text("handoff.note", &m.note)?;
            check_opt_non_neg_finite("handoff.visual_displacement_px", m.visual_displacement_px)?;
            check_opt_non_neg_finite("handoff.browser_cls", m.browser_cls)?;
            check_opt_non_neg_finite("handoff.first_present_ms", m.first_present_ms)?;
        }
        if self.notes.len() > MAX_NOTES {
            return Err(len_exceeds_max_err_cold("notes", self.notes.len(), MAX_NOTES));
        }
        for note in &self.notes {
            check_bounded_text("notes[]", note)?;
        }
        Ok(())
    }

    fn validate_capabilities_and_interactive(
        &self,
        asset_paths: &BTreeSet<&str>,
    ) -> Result<(), String> {
        if self.capabilities.requires_network {
            return Err("preview bundles must not require network access".to_owned());
        }
        if self.capabilities.requires_credentials {
            return Err("preview bundles must not require live credentials".to_owned());
        }
        check_bounded_text(
            "capabilities.jspi_min_browsers",
            &self.capabilities.jspi_min_browsers,
        )?;
        if self.capabilities.baseline_comparison != self.diff.has_baseline {
            return Err("capabilities.baseline_comparison must match diff.has_baseline".to_owned());
        }
        if self.capabilities.interactive_available != self.interactive.is_some() {
            return Err(
                "capabilities.interactive_available must match presence of interactive spec"
                    .to_owned(),
            );
        }
        if let Some(spec) = &self.interactive {
            require_asset(asset_paths, "interactive.entry_js", &spec.entry_js)?;
            require_asset(asset_paths, "interactive.wasm_asset", &spec.wasm_asset)?;
            require_asset(asset_paths, "interactive.loader_js", &spec.loader_js)?;
            if spec.total_bytes > MAX_TOTAL_BUNDLE_BYTES {
                return Err(invalid(format_args!(
                    "interactive.total_bytes {} exceeds limit {MAX_TOTAL_BUNDLE_BYTES}",
                    spec.total_bytes
                )));
            }
            if spec.requires_jspi != self.capabilities.requires_jspi {
                return Err(
                    "capabilities.requires_jspi must match interactive.requires_jspi".to_owned(),
                );
            }
            if spec.requires_webgpu != self.capabilities.requires_webgpu {
                return Err(
                    "capabilities.requires_webgpu must match interactive.requires_webgpu"
                        .to_owned(),
                );
            }
            if spec.supports_webgl2 != self.capabilities.supports_webgl2 {
                return Err(
                    "capabilities.supports_webgl2 must match interactive.supports_webgl2"
                        .to_owned(),
                );
            }
            check_non_empty_text("interactive.mount_id", &spec.mount_id)?;
            if !spec
                .mount_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(invalid(format_args!("unsafe interactive.mount_id {:?}", spec.mount_id)));
            }
        } else if self.capabilities.requires_jspi
            || self.capabilities.requires_webgpu
            || self.capabilities.supports_webgl2
        {
            return Err(
                "static-only bundle cannot declare requires_jspi, requires_webgpu, or supports_webgl2"
                    .to_owned(),
            );
        }
        Ok(())
    }

    fn validate_security(&self) -> Result<(), String> {
        let expected = canonical_security_policy(self.interactive.is_some());
        if self.security.meta_csp != expected.meta_csp {
            return Err("security.meta_csp does not match canonical preview CSP policy".to_owned());
        }
        if self.security.frame_csp != expected.frame_csp {
            return Err(
                "security.frame_csp does not match canonical snapshot frame CSP policy".to_owned(),
            );
        }
        if self.security.iframe_sandbox != expected.iframe_sandbox {
            return Err(
                "security.iframe_sandbox must be empty (\"\") for full isolation".to_owned(),
            );
        }
        if self.security.referrer_policy != expected.referrer_policy {
            return Err("security.referrer_policy must be \"no-referrer\"".to_owned());
        }
        if self.security.recommended_headers.len() > MAX_RECOMMENDED_HEADERS {
            return Err(invalid(format_args!(
                "security.recommended_headers length {} exceeds limit {MAX_RECOMMENDED_HEADERS}",
                self.security.recommended_headers.len()
            )));
        }
        for (name, value) in &self.security.recommended_headers {
            check_non_empty_text("security.recommended_headers[].name", name)?;
            check_non_empty_text("security.recommended_headers[].value", value)?;
            if name.contains(['\r', '\n']) || value.contains(['\r', '\n']) {
                return Err(
                    "security.recommended_headers entries must not contain CR or LF".to_owned(),
                );
            }
        }
        check_bounded_text(
            "security.origin_isolation_note",
            &self.security.origin_isolation_note,
        )?;
        Ok(())
    }
}

#[cold]
#[inline(never)]
fn len_exceeds_max_err_cold(field: &str, len: usize, max: usize) -> String {
    format!("{field} length {len} exceeds maximum {max}")
}

fn require_asset(known: &BTreeSet<&str>, field: &str, path: &str) -> Result<(), String> {
    if !is_safe_relative_asset_path(path) {
        return Err(asset_ref_err_cold(field, "has unsafe relative asset path", path));
    }
    if !known.contains(path) {
        return Err(asset_ref_err_cold(field, "references missing asset", path));
    }
    Ok(())
}

#[cold]
#[inline(never)]
fn asset_ref_err_cold(field: &str, what: &str, path: &str) -> String {
    format!("{field} {what} {path:?}")
}

fn check_non_empty_text(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(field_err_cold(field, "must not be empty"));
    }
    check_bounded_text(field, value)
}

fn check_bounded_text(field: &str, value: &str) -> Result<(), String> {
    if value.len() > MAX_TEXT_FIELD_BYTES {
        return Err(text_too_long_err_cold(field, value.len()));
    }
    if value.contains('\0') {
        return Err(field_err_cold(field, "must not contain NUL bytes"));
    }
    Ok(())
}

/// `{field} {what}` for rejected manifest text fields, outlined off the validation fast path.
#[cold]
#[inline(never)]
fn field_err_cold(field: &str, what: &str) -> String {
    [field, " ", what].concat()
}

#[cold]
#[inline(never)]
fn text_too_long_err_cold(field: &str, len: usize) -> String {
    format!("{field} length {len} exceeds limit {MAX_TEXT_FIELD_BYTES}")
}

fn check_opt_text(field: &str, value: Option<&str>) -> Result<(), String> {
    if let Some(v) = value {
        check_bounded_text(field, v)?;
    }
    Ok(())
}

fn check_opt_non_neg_finite(field: &str, value: Option<f64>) -> Result<(), String> {
    if let Some(v) = value
        && !(v.is_finite() && v >= 0.0)
    {
        return Err(invalid(format_args!("{field} must be finite and >= 0; got {v}")));
    }
    Ok(())
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}
