//! Platform factory helpers wiring [`crate::platform::make_platform`],
//! [`crate::platform::make_platform_with`], and [`crate::platform::PlatformBuilder`] to
//! [`super::WindowsPlatform`].

#![forbid(unsafe_code)]

use std::path::Path;
use std::sync::Arc;

use crate::config::UpdaterConfig;
use crate::feed::Feed;
use crate::hooks::UpdateHooks;
use crate::platform::Platform;
use crate::store::{FileUpdateStore, UpdateStore};
use crate::transport::Transport;

use super::{WindowsOptions, WindowsPlatform, default_updates_dir};

/// Constructs the default [`Platform`] backend for [`crate::platform::make_platform`].
///
/// Always returns `None` without a feed; use [`crate::platform::make_platform_with`],
/// [`crate::platform::PlatformBuilder`], or [`WindowsPlatform::build`].
pub fn platform(_exe: &Path, _config: &UpdaterConfig) -> Option<Arc<dyn Platform>> {
    None
}

pub(crate) fn platform_with(
    exe: &Path,
    config: UpdaterConfig,
    opts: Option<WindowsOptions>,
    feed: Arc<dyn Feed>,
    transport: Arc<dyn Transport>,
    store: Option<Arc<dyn UpdateStore>>,
    hooks: Option<Arc<dyn UpdateHooks>>,
) -> Option<Arc<dyn Platform>> {
    let store: Arc<dyn UpdateStore> = match store {
        Some(store) => store,
        None => {
            let root = exe.parent()?;
            let updates_dir = default_updates_dir(root, config.updates_dir.as_deref());
            Arc::new(FileUpdateStore::new(updates_dir.join("updater-store.json")))
        }
    };
    WindowsPlatform::build(
        exe,
        config,
        feed,
        transport,
        Some(store),
        hooks,
        opts.unwrap_or_default(),
    )
    .map(|p| p as Arc<dyn Platform>)
}
