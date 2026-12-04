//! GPU-free scene and story discovery.
use super::{Args, AppSpec};

pub(crate) fn scenes<S>(spec: &AppSpec<S>) -> serde_json::Value {
    serde_json::json!(spec.scenes.iter().map(|(name, _)| *name).collect::<Vec<_>>())
}

pub(crate) fn list<S: 'static>(app: &mut crate::App<S>, args: &Args) -> Result<bool, String> {
    if let Some(path) = &args.list_stories {
        let stories = app.playground.take().filter(crate::Playground::is_enabled)
            .map_or_else(|| serde_json::json!([]), |playground| crate::playground::manifest(playground, &app.spec));
        let text = serde_json::to_string_pretty(&stories).map_err(|e| e.to_string())?;
        if let Some(path) = path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
        } else {
            println!("{text}");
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
