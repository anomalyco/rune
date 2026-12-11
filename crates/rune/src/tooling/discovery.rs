//! GPU-free scene and story discovery.
use super::{Args, AppSpec};

pub(crate) fn scenes<S>(spec: &AppSpec<S>) -> serde_json::Value {
    serde_json::json!(spec.scenes.iter().map(|(name, _)| *name).collect::<Vec<_>>())
}

pub(crate) fn list<S: 'static>(app: &mut crate::App<S>, args: &Args) -> Result<bool, String> {
    if let Some(path) = &args.list_stories {
        use std::io::Write as _;
        let stories = app.playground.take().filter(crate::Playground::is_enabled)
            .map_or_else(|| serde_json::json!([]), |playground| crate::playground::manifest(playground, &app.spec));
        if let Some(path) = path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(parent).map_err(|e| path_err(parent, &e))?;
            }
            let file = std::fs::File::create(path).map_err(|e| path_err(path, &e))?;
            let mut writer = std::io::BufWriter::new(file);
            serde_json::to_writer_pretty(&mut writer, &stories).map_err(|e| path_err(path, &e))?;
            writer.flush().map_err(|e| path_err(path, &e))?;
        } else {
            let stdout = std::io::stdout();
            let mut writer = std::io::BufWriter::new(stdout.lock());
            serde_json::to_writer_pretty(&mut writer, &stories).map_err(|e| e.to_string())?;
            writer.write_all(b"\n").and_then(|()| writer.flush()).map_err(|e| e.to_string())?;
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
