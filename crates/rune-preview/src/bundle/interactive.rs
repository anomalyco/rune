//! Content-addressed insertion of an interactive `wasm-bindgen` story build into a preview bundle.

use super::pool::AssetPool;
use super::{InteractiveInput, NamedBytes, is_svg_asset, split_name_ext};
use crate::manifest::{
    AssetRole, InteractiveSpec, MAX_ASSET_DEPTH, RECOMMENDED_INTERACTIVE_WARN_BYTES, hex_prefix,
    is_safe_relative_subpath,
};
use crate::render::render_interactive_loader_js;
use crate::sanitize::validate_svg_still;

/// Inserts an interactive `wasm-bindgen` artifact tree under a single content-addressed root
/// `assets/<tree-hash>-interactive/...`, preserving nested relative paths (such as
/// `snippets/<hash>/src/platform/web/bridge.js`) so relative ES module imports resolve intact.
pub(super) fn insert_interactive_tree(
    pool: &mut AssetPool,
    mut inter: InteractiveInput,
) -> Result<InteractiveSpec, String> {
    let loader_text = render_interactive_loader_js();
    let loader_js = pool.insert(
        AssetRole::InteractiveLoader,
        "preview-loader",
        "js",
        "text/javascript; charset=utf-8",
        loader_text.into_bytes(),
    )?;

    // One segment is used by `<tree-hash>-interactive` directly beneath `assets/`.
    let max_sub_depth = MAX_ASSET_DEPTH.saturating_sub(1);
    let entry_rel = normalize_interactive_rel(&inter.entry_js.name, max_sub_depth)?;
    let wasm_rel = normalize_interactive_rel(&inter.wasm.name, max_sub_depth)?;
    let mut normalized_support: Vec<(String, NamedBytes)> =
        Vec::with_capacity(inter.support_files.len());
    for file in inter.support_files.drain(..) {
        let rel = normalize_interactive_rel(&file.name, max_sub_depth)?;
        if is_svg_asset(&file.media_type, split_name_ext(&rel, "asset", "").1) {
            validate_svg_still(&file.bytes)?;
        }
        normalized_support.push((rel, file));
    }
    normalized_support.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.name.cmp(&b.1.name))
            .then_with(|| a.1.bytes.cmp(&b.1.bytes))
    });

    let mut digest_items: Vec<(&str, &[u8])> = Vec::with_capacity(2 + normalized_support.len());
    digest_items.push((&entry_rel, &inter.entry_js.bytes));
    digest_items.push((&wasm_rel, &inter.wasm.bytes));
    for (rel, file) in &normalized_support {
        digest_items.push((rel.as_str(), &file.bytes));
    }
    digest_items.sort_unstable_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));

    let mut hasher = rune_core::blake3::Hasher::new();
    for (rel, bytes) in digest_items {
        let rlen = u64::try_from(rel.len()).unwrap_or(u64::MAX);
        let blen = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        hasher.update(&rlen.to_le_bytes());
        hasher.update(rel.as_bytes());
        hasher.update(&blen.to_le_bytes());
        hasher.update(bytes);
    }
    let tree_root = format!(
        "assets/{}-interactive",
        hex_prefix(hasher.finalize().to_hex().as_str())
    );

    let mut inter_bytes = 0u64;
    inter_bytes = checked_add_len(inter_bytes, inter.wasm.bytes.len())?;
    let wasm_asset = pool.insert_exact(
        AssetRole::InteractiveWasm,
        [tree_root.as_str(), "/", wasm_rel.as_str()].concat(),
        &inter.wasm.media_type,
        inter.wasm.bytes,
    )?;
    inter_bytes = checked_add_len(inter_bytes, inter.entry_js.bytes.len())?;
    let entry_js = pool.insert_exact(
        AssetRole::InteractiveGlue,
        [tree_root.as_str(), "/", entry_rel.as_str()].concat(),
        &inter.entry_js.media_type,
        inter.entry_js.bytes,
    )?;
    for (rel, file) in normalized_support {
        inter_bytes = checked_add_len(inter_bytes, file.bytes.len())?;
        pool.insert_exact(
            AssetRole::InteractiveSupport,
            [tree_root.as_str(), "/", rel.as_str()].concat(),
            &file.media_type,
            file.bytes,
        )?;
    }

    Ok(InteractiveSpec {
        entry_js,
        wasm_asset,
        loader_js,
        total_bytes: inter_bytes,
        requires_jspi: inter.requires_jspi,
        requires_webgpu: inter.requires_webgpu,
        supports_webgl2: inter.supports_webgl2,
        oversized_warning: inter_bytes > RECOMMENDED_INTERACTIVE_WARN_BYTES,
        mount_id: "rune-interactive-stage".to_owned(),
    })
}

fn normalize_interactive_rel(raw: &str, max_segments: usize) -> Result<String, String> {
    if raw.contains('\\') {
        return Err(invalid(format_args!(
            "interactive asset relative path must use '/' separators: {raw:?}"
        )));
    }
    let trimmed = raw.strip_prefix("./").unwrap_or(raw);
    if !is_safe_relative_subpath(trimmed, max_segments) {
        return Err(invalid(format_args!("unsafe interactive asset relative path {raw:?}")));
    }
    Ok(trimmed.to_owned())
}

/// Builds an error message off the validation fast path.
#[cold]
#[inline(never)]
fn invalid(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

fn checked_add_len(acc: u64, len: usize) -> Result<u64, String> {
    let add = u64::try_from(len).unwrap_or(u64::MAX);
    acc.checked_add(add)
        .ok_or_else(|| "interactive payload byte size overflowed u64".to_owned())
}
