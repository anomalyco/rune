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

/// Checks `HKLM\<policy_subkey>` and `HKCU\<policy_subkey>` for a non-zero `DisableUpdates` value
/// even when the optional `win-install` feature is disabled.
pub(super) fn updates_disabled_by_policy(policy_subkey: &str) -> bool {
    #[cfg(feature = "win-install")]
    {
        crate::win_install::updates_disabled_by_policy(policy_subkey)
    }
    #[cfg(not(feature = "win-install"))]
    {
        use rune_core::win_reg::{CURRENT_USER, LOCAL_MACHINE, RegKey};
        use rune_win32::Win32::System::Registry::{REG_DWORD, REG_QWORD};

        if policy_subkey.is_empty() {
            return false;
        }
        let read_u32 = |key: &RegKey, name: &str| -> Option<u32> {
            if let Ok(v) = key.get_u32(name) {
                return Some(v);
            }
            let val = key.get_value(name).ok()?;
            match (val.ty(), val.as_bytes()) {
                (REG_DWORD, bytes) => Some(u32::from_le_bytes(bytes.try_into().ok()?)),
                (REG_QWORD, bytes) => u32::try_from(u64::from_le_bytes(bytes.try_into().ok()?)).ok(),
                _ => None,
            }
        };
        [LOCAL_MACHINE, CURRENT_USER].into_iter().any(|hive| {
            hive.open(policy_subkey)
                .ok()
                .and_then(|key| read_u32(&key, "DisableUpdates"))
                .is_some_and(|v| v != 0)
        })
    }
}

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
            let versioned = super::versioned::VersionedLayout::detect(exe);
            let root = versioned.as_ref().map_or_else(|| exe.parent(), |l| Some(l.root()))?;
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
