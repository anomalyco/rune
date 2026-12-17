//! GPU-free scene and story discovery.
use super::{Args, AppSpec};

#[doc(hidden)] pub fn scenes<S>(spec: &AppSpec<S>) -> rune_json::Value {
    rune_json::json!(spec.scenes.iter().map(|(name, _)| *name).collect::<Vec<_>>())
}

#[doc(hidden)] pub fn list<S: 'static>(app: &mut crate::App<S>, args: &Args) -> Result<bool, String> {
    if let Some(path) = &args.list_stories {
        use std::io::Write as _;
        let stories = app.playground.take().filter(crate::app::tooling_hooks::ErasedPlayground::is_enabled)
            .map_or_else(|| rune_json::json!([]), |playground| playground.into_manifest(&app.spec));
        if let Some(path) = path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|e| path_err(parent, &e))?;
            }
            let bytes = rune_json::to_vec_pretty(&stories).map_err(|e| path_err(path, &e))?;
            std::fs::write(path, bytes).map_err(|e| path_err(path, &e))?;
        } else {
            let stdout = std::io::stdout();
            let mut bytes = rune_json::to_vec_pretty(&stories).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            let mut writer = stdout.lock();
            writer.write_all(&bytes).and_then(|()| writer.flush()).map_err(|e| e.to_string())?;
        }
        return Ok(true);
    }
    if args.list_scenes {
        if args.json { println!("{}", scenes(&app.spec)); }
        else { for (name, _) in app.spec.scenes { println!("{name}"); } }
        return Ok(true);
    }
    Ok(false)
}

/// `path: e`, built off the hot path only when a write fails.
#[cold]
#[inline(never)]
fn path_err(path: &std::path::Path, e: &dyn std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}
