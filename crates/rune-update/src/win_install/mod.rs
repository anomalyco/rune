//! Generic per-user Windows installation, registration, shortcut, URL scheme, file association,
//! PE version, `RNWINSETUP_V1` overlay, and build-script resource embedding primitives.
//!
//! Contains zero application-specific constants or Electron migration logic: host applications
//! supply a [`ProductSpec`] describing their executable, optional companion library, AppUserModelID,
//! URL schemes, file associations, and channel pair.
//!
//! ## Owned-Install Contract
//!
//! Every per-user Windows installation managed by `rune-update` follows a single explicit layout
//! shared between the self-extracting `setup.exe` (`RNWINSETUP_V1` overlay / `--install-windows`),
//! in-app self-updates (`--apply-update`), and `--uninstall`:
//!
//! 1. **Install root:** `%LOCALAPPDATA%\Programs\<ProductSpec::folder>` by default (or a custom
//!    directory validated by [`InstallLocation::resolve`] that never overlaps protected Windows or
//!    user-data folders).
//! 2. **Atomic install receipt (`<root>\install.json`):** Written via `install.json.partial` +
//!    atomic rename with required schema:
//!    `{"app": "<slug>", "artifact": "<artifact>", "channel": "<feed_channel>", "method": "direct", "root": "<root>"}`
//!    plus optional backwards-compatible `"shortcut_basename"`, `"scheme"`, `"extra_schemes"`, and
//!    `"file_types"` fields (omitted when empty) so `--uninstall` without an explicit host
//!    [`ProductSpec`] removes custom-named shortcuts and every registered URL scheme and file
//!    association. Verification accepts
//!    `channel == feed_channel || channel == build_channel` and
//!    `artifact == spec.artifact || spec.accepted_artifacts.contains(artifact)`.
//! 3. **Apps & features Uninstall entry:**
//!    `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\<app_id>` carrying `DisplayName`,
//!    `DisplayVersion`, `DisplayIcon`, `Publisher`, `InstallLocation`, `UninstallString`,
//!    `QuietUninstallString`, `NoModify`, `NoRepair`, `EstimatedSize`, and optional `URLInfoAbout`.
//! 4. **Shell shortcuts & toast notification identity:** Start menu `.lnk` (and optional Desktop
//!    `.lnk`) stamped with `PKEY_AppUserModel_ID` (`AppUserModel.ID` = `app_id`) and
//!    `PKEY_AppUserModel_ToastActivatorCLSID` (`ToastActivatorCLSID` = deterministic COM CLSID
//!    derived from `app_id`), paired with `HKCU\Software\Classes\AppUserModelId\<app_id>` and
//!    `HKCU\Software\Classes\CLSID\<clsid>\LocalServer32`.
//! 5. **URL schemes & file associations:** Every scheme in [`ProductSpec::effective_schemes`] and
//!    every [`WinFileAssoc`] (`HKCU\Software\Classes\.<ext>\OpenWithProgids` +
//!    `HKCU\Software\Classes\<prog_id>\shell\open\command`), removed on [`unregister`] ONLY when
//!    the registered command points inside `root`.
//! 6. **Ownership (`resolve_owned`):** In-app self-update treats `root` as an owned installation
//!    when [`has_receipt`] validates `<root>\install.json`, OR when `<root>\install.json` is
//!    absent and an `HKCU\...\Uninstall` entry keyed by `spec.app_id` or an explicit
//!    `spec.family_ids` entry (never `family_prefix`) points at `root` (backfilling `install.json`
//!    atomically),
//!    or when explicitly unlocked for unsigned local testing (`force_owned` /
//!    `WindowsPublisherPolicy::Disabled`).

// Workspace lints deny unsafe_code here; narrow Win32/COM FFI leaf functions opt in locally.

pub mod product;
#[cfg(all(
    feature = "win-resources",
    not(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))
))]
pub mod resources;

#[cfg(feature = "win-install")]
pub mod overlay;
#[cfg(all(feature = "win-install", any(windows, test)))]
mod uninstall_temp;
#[cfg(feature = "win-install")]
mod zip;

#[cfg(all(windows, feature = "win-install"))]
pub mod adopt;
#[cfg(all(test, windows, feature = "win-install", feature = "runtime"))]
mod adopt_tests;
#[cfg(all(windows, feature = "win-install"))]
pub mod assoc;
#[cfg(all(windows, feature = "win-install"))]
pub mod cli;
#[cfg(all(windows, feature = "win-install"))]
pub mod folders;
#[cfg(all(windows, feature = "win-install"))]
pub mod location;
#[cfg(all(windows, feature = "win-install"))]
pub mod process;
#[cfg(all(windows, feature = "win-install"))]
pub mod ready;
#[cfg(all(windows, feature = "win-install"))]
pub mod receipt;
#[cfg(all(windows, feature = "win-install"))]
pub mod registry;
#[cfg(all(windows, feature = "win-install"))]
pub mod scheme;
#[cfg(all(windows, feature = "win-install"))]
pub mod shortcut;
#[cfg(all(windows, feature = "win-install"))]
pub mod ui;
#[cfg(all(windows, feature = "win-install"))]
mod uninstall;

pub use product::{
    DEFAULT_NOTIFICATION_ICON, ProductIdentity, ProductSpec, WinFileAssoc, folder_of,
};

#[cfg(feature = "win-install")]
pub use overlay::{
    MAX_SETUP_META_BYTES, OVERLAY_FOOTER_SIZE, OVERLAY_MAGIC, OverlayFooter, OverlayInfo,
    PeLayout, SetupMeta, append_overlay, extract_archive, extract_archive_bytes,
    extract_overlay_payload, parse_pe_layout_reader, read_overlay, read_overlay_from_bytes,
    peek_overlay_from_path, read_overlay_from_path, strip_pe_cert_table,
    verify_overlay_payload_at_path,
};

#[cfg(all(windows, feature = "win-install"))]
pub use adopt::{AdoptOutcome, ForeignInstall};
#[cfg(all(windows, feature = "win-install", feature = "runtime"))]
pub use adopt::adopt;
#[cfg(all(
    windows,
    feature = "win-install",
    feature = "runtime",
    any(test, feature = "test-hooks")
))]
pub use adopt::adopt_in;
#[cfg(all(windows, feature = "win-install"))]
pub use assoc::{CLASSES_KEY, command_points_inside};
#[cfg(all(windows, feature = "win-install"))]
pub use cli::{
    BeforeRemoveFn, DEFAULT_BEFORE_REMOVE_TIMEOUT, InstallCliOptions, UninstallCleanupOptions,
    UninstallCliOptions, UninstallContext, WIN_INSTALL_MARKER, WinInstallHostOptions,
    run_if_asked_with_options, run_if_asked_with_product, run_if_asked_with_ui,
};
#[cfg(all(windows, feature = "win-install"))]
pub use ui::{DEFAULT_ICON_RESOURCE_ID, InstallUiText};
#[cfg(all(windows, feature = "win-install"))]
pub use self::ops::{
    Identity, default_root, installed_root, other_installs, refresh, refresh_under, register,
    remove_dir, repair_scheme, settle_identity, unregister,
};
#[cfg(all(windows, feature = "win-install", any(test, feature = "test-hooks")))]
pub use self::ops::{
    InstallTargets, TEST_CLASSES_KEY_ENV, TEST_DESKTOP_DIR_ENV, TEST_START_MENU_DIR_ENV,
    TEST_UNINSTALL_KEY_ENV, refresh_in, register_in, unregister_in,
};
#[cfg(all(windows, feature = "win-install"))]
pub use location::{InstallLocation, checked_path, checked_path_for};
#[cfg(all(windows, feature = "win-install"))]
pub use process::{
    close_for_install, close_running, file_sha256, raw_command_line, running_exe,
    running_for_install, running_under,
};
#[cfg(all(windows, feature = "win-install"))]
pub use ready::{
    LEGACY_READY_GRACE, ReadyOwner, ReadySweepContext, StageReceipt, bundle_version,
    clear_stage_receipt, is_retirable_dead_pid_ready, is_superseded_version, parse_ready_owner,
    pick_highest_ready_candidate,
    process_gone, read_pe_version, read_stage_receipt, should_retire_legacy_staged,
    should_retire_ready, stage_receipt_path, strip_prefix_ci, write_stage_receipt,
    write_stage_receipt_with_channel,
};
#[cfg(all(windows, feature = "win-install"))]
pub use receipt::{RECEIPT, has_receipt, installed_by_setup, write_receipt};
#[cfg(all(windows, feature = "win-install"))]
pub use registry::{UNINSTALL_KEY, updates_disabled_by_policy};
#[cfg(all(windows, feature = "win-install"))]
pub use scheme::{SchemeWrite, command_is_current, may_write_scheme, same_path};

#[cfg(all(windows, feature = "win-install"))]
mod ops {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::product::ProductSpec;
    use super::scheme::{SchemeWrite, may_write_scheme, same_path};
    use super::{assoc, folders, registry, shortcut};

    /// Test-only env var overriding `HKCU\...\Uninstall` for isolated installer tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub const TEST_UNINSTALL_KEY_ENV: &str = "RUNE_UPDATE_TEST_UNINSTALL_KEY";
    /// Test-only env var overriding `HKCU\Software\Classes` for isolated installer tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub const TEST_CLASSES_KEY_ENV: &str = "RUNE_UPDATE_TEST_CLASSES_KEY";
    /// Test-only env var overriding the Start menu `Programs` shortcut directory.
    #[cfg(any(test, feature = "test-hooks"))]
    pub const TEST_START_MENU_DIR_ENV: &str = "RUNE_UPDATE_TEST_START_MENU_DIR";
    /// Test-only env var overriding the Desktop shortcut directory.
    #[cfg(any(test, feature = "test-hooks"))]
    pub const TEST_DESKTOP_DIR_ENV: &str = "RUNE_UPDATE_TEST_DESKTOP_DIR";

    /// Parameterized registry and shortcut roots used by [`register_in`], [`refresh_in`], and
    /// [`unregister_in`] so tests can exercise the full Windows registration lifecycle against
    /// isolated `HKCU` subtrees and temporary shortcut folders without touching the user's real
    /// Windows profile.
    #[derive(Clone, Debug)]
    pub struct InstallTargets {
        pub uninstall_key: String,
        pub classes_key: String,
        pub start_menu_dir: Option<PathBuf>,
        pub desktop_dir: Option<PathBuf>,
        pub taskbar_pins_dir: Option<PathBuf>,
        pub notify_shell: bool,
        pub clear_toast_history: bool,
    }

    impl InstallTargets {
        /// Standard per-user Windows registry and shell folder targets.
        pub fn system() -> Self {
            Self {
                uninstall_key: registry::UNINSTALL_KEY.to_owned(),
                classes_key: assoc::CLASSES_KEY.to_owned(),
                start_menu_dir: folders::programs(),
                desktop_dir: folders::desktop(),
                taskbar_pins_dir: folders::taskbar_pins(),
                notify_shell: true,
                clear_toast_history: true,
            }
        }

        /// Builds isolated test targets from `RUNE_UPDATE_TEST_*` environment variables under
        /// `#[cfg(any(test, feature = "test-hooks"))]`.
        ///
        /// Always fails closed if any required override (`RUNE_UPDATE_TEST_UNINSTALL_KEY`,
        /// `RUNE_UPDATE_TEST_CLASSES_KEY`, `RUNE_UPDATE_TEST_START_MENU_DIR`) is missing or points
        /// at real `HKCU` hives / real Start menu or Desktop folders, so test-hook builds can
        /// never silently fall back to the live user profile.
        #[cfg(any(test, feature = "test-hooks"))]
        pub fn from_env_or_system() -> Result<Self, String> {
            let env_str = |k: &str| {
                std::env::var_os(k)
                    .and_then(|v| v.into_string().ok())
                    .filter(|s| !s.is_empty())
            };
            let env_path = |k: &str| {
                std::env::var_os(k)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            };
            let uninstall_key = env_str(TEST_UNINSTALL_KEY_ENV).ok_or_else(|| {
                format!(
                    "test-hooks install isolation requires {TEST_UNINSTALL_KEY_ENV}, {TEST_CLASSES_KEY_ENV}, and {TEST_START_MENU_DIR_ENV} (refusing fallback to live HKCU)"
                )
            })?;
            let classes_key = env_str(TEST_CLASSES_KEY_ENV).ok_or_else(|| {
                format!(
                    "test-hooks install isolation requires {TEST_CLASSES_KEY_ENV} alongside {TEST_UNINSTALL_KEY_ENV} and {TEST_START_MENU_DIR_ENV} (refusing fallback to live HKCU)"
                )
            })?;
            let start_menu_dir = env_path(TEST_START_MENU_DIR_ENV).ok_or_else(|| {
                format!(
                    "test-hooks install isolation requires {TEST_START_MENU_DIR_ENV} alongside {TEST_UNINSTALL_KEY_ENV} and {TEST_CLASSES_KEY_ENV} (refusing fallback to live Start menu)"
                )
            })?;
            let desktop = env_path(TEST_DESKTOP_DIR_ENV);
            if uninstall_key.eq_ignore_ascii_case(registry::UNINSTALL_KEY) {
                return Err(format!(
                    "{TEST_UNINSTALL_KEY_ENV} must not point at real {}",
                    registry::UNINSTALL_KEY
                ));
            }
            if classes_key.eq_ignore_ascii_case(assoc::CLASSES_KEY) {
                return Err(format!(
                    "{TEST_CLASSES_KEY_ENV} must not point at real {}",
                    assoc::CLASSES_KEY
                ));
            }
            if folders::programs().is_some_and(|real| same_path(&real, &start_menu_dir)) {
                return Err(format!(
                    "{TEST_START_MENU_DIR_ENV} must not point at the real Start menu folder"
                ));
            }
            if let Some(ref d) = desktop
                && folders::desktop().is_some_and(|real| same_path(&real, d))
            {
                return Err(format!(
                    "{TEST_DESKTOP_DIR_ENV} must not point at the real Desktop folder"
                ));
            }
            Ok(Self {
                uninstall_key,
                classes_key,
                start_menu_dir: Some(start_menu_dir),
                desktop_dir: desktop,
                taskbar_pins_dir: None,
                notify_shell: false,
                clear_toast_history: false,
            })
        }
    }

    /// Whether the running copy matches the registered per-user install or is an independent copy.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Identity {
        Installed,
        Copy,
    }

    /// Default per-user install root: `%LOCALAPPDATA%\Programs\<spec.folder>`.
    pub fn default_root(spec: &ProductSpec) -> Option<PathBuf> {
        Some(folders::user_programs()?.join(&spec.folder))
    }

    /// Sibling uninstall keys in `spec`'s family installed for the current user.
    pub fn other_installs(spec: &ProductSpec) -> Vec<String> {
        registry::other_entries(spec)
    }

    /// Registered `InstallLocation` for `spec.app_id`, if present.
    pub fn installed_root(spec: &ProductSpec) -> Option<PathBuf> {
        registry::entry_root(&spec.app_id)
    }

    /// Registers a per-user install at `root`: Start menu shortcut (and optional Desktop shortcut),
    /// Apps & features uninstall entry, URL schemes, file associations, and notification identity.
    pub fn register(spec: &ProductSpec, root: &Path, desktop_shortcut: bool) -> Result<(), String> {
        register_in(&InstallTargets::system(), spec, root, desktop_shortcut)
    }

    /// Parameterized [`register`] writing to explicit `targets` (used by isolated tests and CLI).
    pub fn register_in(
        targets: &InstallTargets,
        spec: &ProductSpec,
        root: &Path,
        desktop_shortcut: bool,
    ) -> Result<(), String> {
        let exe = root.join(&spec.exe);
        if !exe.is_file() {
            return Err(format!("{} has no {}", root.display(), spec.exe));
        }
        let clsid = spec.toast_activator();
        let workdir = folders::profile().unwrap_or_else(|| root.to_path_buf());
        let link_file = spec.shortcut_file_name()?;
        let start_dir = targets
            .start_menu_dir
            .as_deref()
            .ok_or_else(|| "no Start menu folder configured".to_owned())?;
        shortcut::create(
            &start_dir.join(&link_file),
            &exe,
            &spec.app_id,
            Some(clsid.as_str()),
            &spec.name,
            &workdir,
        )?;
        if desktop_shortcut {
            let desktop_dir = targets
                .desktop_dir
                .as_deref()
                .ok_or_else(|| "no Desktop folder configured".to_owned())?;
            shortcut::create(
                &desktop_dir.join(&link_file),
                &exe,
                &spec.app_id,
                Some(clsid.as_str()),
                &spec.name,
                &workdir,
            )?;
        }
        registry::write_entry_under(&targets.uninstall_key, spec, root, size_kb(root))?;
        assoc::write_all_under(&targets.classes_key, spec, &exe)?;
        registry::write_identity_under(&targets.classes_key, spec, root)?;
        if targets.notify_shell {
            folders::associations_changed();
        }
        Ok(())
    }

    /// Refreshes Apps & features version/size, notification identity, URL schemes, file
    /// associations, and existing shortcut toast activator CLSIDs after an update swaps `root`.
    /// No-op if `root` is not registered for `spec`.
    pub fn refresh(spec: &ProductSpec, root: &Path) -> Result<bool, String> {
        refresh_in(&InstallTargets::system(), spec, root)
    }

    /// Parameterized [`refresh`] operating against explicit `targets`.
    pub fn refresh_in(
        targets: &InstallTargets,
        spec: &ProductSpec,
        root: &Path,
    ) -> Result<bool, String> {
        if !registry::entry_root_under(&targets.uninstall_key, &spec.app_id)
            .is_some_and(|r| same_path(&r, root))
        {
            return Ok(false);
        }
        registry::write_entry_under(&targets.uninstall_key, spec, root, size_kb(root))?;
        registry::write_identity_under(&targets.classes_key, spec, root)?;
        let exe = root.join(&spec.exe);
        let mut refreshed_shell = false;
        if exe.is_file() {
            assoc::write_all_under(&targets.classes_key, spec, &exe)?;
            refreshed_shell =
                !spec.effective_schemes().is_empty() || !spec.file_types.is_empty();
            let clsid = spec.toast_activator();
            let link_file = spec.shortcut_file_name()?;
            for link in [&targets.start_menu_dir, &targets.desktop_dir]
                .into_iter()
                .flatten()
                .map(|dir| dir.join(&link_file))
            {
                if shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe))
                    && shortcut::app_id_of(&link).is_none_or(|id| id == spec.app_id)
                {
                    shortcut::stamp_toast_clsid(&link, clsid.as_str())?;
                    refreshed_shell = true;
                }
            }
        }
        if refreshed_shell && targets.notify_shell {
            folders::associations_changed();
        }
        Ok(true)
    }

    /// Refreshes an uninstall entry under an explicit `HKCU\<base_key>` without touching shortcuts
    /// or real shell associations (used by isolated tests).
    pub fn refresh_under(base_key: &str, spec: &ProductSpec, root: &Path) -> Result<bool, String> {
        if !registry::entry_root_under(base_key, &spec.app_id).is_some_and(|r| same_path(&r, root))
        {
            return Ok(false);
        }
        registry::write_entry_under(base_key, spec, root, size_kb(root))?;
        Ok(true)
    }

    /// Reports whether `root` is `spec`'s registered install or an independent copy.
    pub fn settle_identity(spec: &ProductSpec, root: &Path) -> Identity {
        if installed_root(spec).is_some_and(|r| same_path(&r, root)) {
            Identity::Installed
        } else {
            Identity::Copy
        }
    }

    /// Re-registers every URL scheme in `spec.effective_schemes()` when running as the registered
    /// install outside `RUNE_DIRS_ROOT` and any scheme went missing or points elsewhere.
    pub fn repair_scheme(spec: &ProductSpec, root: &Path) -> Option<String> {
        let schemes = spec.effective_schemes();
        if schemes.is_empty() {
            return None;
        }
        let exe = root.join(&spec.exe);
        let running = std::env::current_exe().ok();
        let dirs_root = std::env::var_os("RUNE_DIRS_ROOT");
        let entry_root = installed_root(spec);
        let mut repaired = Vec::new();
        for scheme in schemes {
            let command = registry::scheme_command(&scheme);
            let write = SchemeWrite {
                expected_exe: &spec.exe,
                exe_name: running.as_deref().and_then(Path::file_name),
                dirs_root: dirs_root.as_deref(),
                entry_root: entry_root.as_deref(),
                root,
                exe_present: exe.is_file(),
                command: command.as_deref(),
            };
            if may_write_scheme(&write) && registry::write_scheme(&scheme, &spec.name, &exe).is_ok()
            {
                repaired.push(format!("{scheme}://"));
            }
        }
        if repaired.is_empty() {
            return None;
        }
        folders::associations_changed();
        Some(format!("pointed {} at {}", repaired.join(", "), exe.display()))
    }

    /// Removes shortcuts, uninstall entry, owned URL schemes, owned file associations, and
    /// notification identity for `spec`.
    pub fn unregister(spec: &ProductSpec, root: &Path) -> Vec<String> {
        unregister_in(&InstallTargets::system(), spec, root)
    }

    /// Parameterized [`unregister`] operating against explicit `targets`.
    pub fn unregister_in(
        targets: &InstallTargets,
        spec: &ProductSpec,
        root: &Path,
    ) -> Vec<String> {
        let mut done = Vec::new();
        let exe = root.join(&spec.exe);
        let links = [
            &targets.start_menu_dir,
            &targets.desktop_dir,
            &targets.taskbar_pins_dir,
        ];
        if let Ok(link_file) = spec.shortcut_file_name() {
            for link in links.into_iter().flatten().map(|dir| dir.join(&link_file)) {
                let ours = shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe));
                if ours && std::fs::remove_file(&link).is_ok() {
                    done.push(format!("removed {}", link.display()));
                }
            }
        }
        done.extend(registry::remove_entry_if_ours_under(
            &targets.uninstall_key,
            &spec.app_id,
            root,
        ));
        done.extend(assoc::remove_all_if_ours_under(&targets.classes_key, spec, root));
        let identity_ours = registry::identity_owned_by_root_under(&targets.classes_key, spec, root);
        done.extend(registry::remove_identity_if_ours_under(
            &targets.classes_key,
            spec,
            root,
            targets.clear_toast_history,
        ));
        if targets.clear_toast_history && identity_ours && clear_notifications(spec) {
            done.push(format!(
                "cleared {}'s notifications from the notification center",
                spec.app_id
            ));
        }
        if targets.notify_shell {
            folders::associations_changed();
        }
        done
    }

    #[allow(unsafe_code)]
    fn clear_notifications(spec: &ProductSpec) -> bool {
        use core::ffi::c_void;
        use core::mem::{offset_of, size_of};
        use core::ptr;
        use rune_core::com::{
            ComInterface, ComPtr, Guid, HResult, IInspectableVtbl,
            winrt::{ro_get_activation_factory, with_hstring_ref},
        };
        use rune_win32::Win32::System::Com::CoIncrementMTAUsage;

        #[repr(C)]
        #[allow(non_snake_case)]
        struct IToastNotificationManagerStatics2Vtbl {
            base: IInspectableVtbl,
            History: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
        }
        struct IToastNotificationManagerStatics2;
        // SAFETY: Matches `IToastNotificationManagerStatics2` ABI in `windows v0.62.2`.
        unsafe impl ComInterface for IToastNotificationManagerStatics2 {
            type Vtbl = IToastNotificationManagerStatics2Vtbl;
            const IID: Guid = Guid::from_u128(0x7ab93c52_0e48_4750_ba9d_1a4113981847);
        }

        #[repr(C)]
        #[allow(non_snake_case)]
        struct IToastNotificationHistoryVtbl {
            base: IInspectableVtbl,
            _remove_group: usize,
            _remove_group_with_id: usize,
            _remove_grouped_tag_with_id: usize,
            _remove_grouped_tag: usize,
            _remove: usize,
            _clear: usize,
            ClearWithId: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
        }
        struct IToastNotificationHistory;
        // SAFETY: Matches `IToastNotificationHistory` ABI in `windows v0.62.2`.
        unsafe impl ComInterface for IToastNotificationHistory {
            type Vtbl = IToastNotificationHistoryVtbl;
            const IID: Guid = Guid::from_u128(0x5caddc63_01d3_4c97_986f_0533483fee14);
        }

        const _: () = {
            const PTR: usize = size_of::<usize>();
            assert!(size_of::<IToastNotificationManagerStatics2Vtbl>() == 7 * PTR);
            assert!(offset_of!(IToastNotificationManagerStatics2Vtbl, History) == 6 * PTR);
            assert!(size_of::<IToastNotificationHistoryVtbl>() == 13 * PTR);
            assert!(offset_of!(IToastNotificationHistoryVtbl, ClearWithId) == 12 * PTR);
        };

        const CLASS: &str = "Windows.UI.Notifications.ToastNotificationManager";
        let factory = match ro_get_activation_factory::<IToastNotificationManagerStatics2>(CLASS) {
            Ok(f) => f,
            Err(HResult::CO_E_NOTINITIALIZED) => {
                // Match `windows-core`'s factory loader: keep the MTA alive without binding this
                // thread to an apartment, then retry once.
                let mut cookie = ptr::null_mut();
                // SAFETY: `cookie` is a writable out-parameter for `CoIncrementMTAUsage`.
                unsafe { CoIncrementMTAUsage(&raw mut cookie) };
                let Ok(f) = ro_get_activation_factory::<IToastNotificationManagerStatics2>(CLASS)
                else {
                    return false;
                };
                f
            }
            Err(_) => return false,
        };
        let mut raw_history = ptr::null_mut();
        // SAFETY: `factory` is live and `raw_history` receives one owned history reference.
        if unsafe { (factory.vtbl().History)(factory.as_raw(), &raw mut raw_history) }.is_err() {
            return false;
        }
        // SAFETY: `History` succeeded and transferred one owned reference to `raw_history`.
        let Some(history) = (unsafe { ComPtr::<IToastNotificationHistory>::from_raw(raw_history) })
        else {
            return false;
        };
        with_hstring_ref(&spec.app_id, |id| {
            // SAFETY: `history` is live and `id` is a valid fast-pass `HSTRING` for this call.
            unsafe { (history.vtbl().ClearWithId)(history.as_raw(), id) }.ok()
        })
        .is_ok()
    }

    // Windows-only: `set_readonly(false)` clears `FILE_ATTRIBUTE_READONLY`, not Unix permissions.
    #[allow(clippy::permissions_set_readonly_false)]
    fn clear_readonly_tree(root: &Path) {
        use std::os::windows::fs::MetadataExt as _;
        let mut stack = vec![(root.to_path_buf(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(meta) = std::fs::symlink_metadata(&dir) else {
                continue;
            };
            if depth > 32 || meta.file_type().is_symlink() || meta.file_attributes() & 0x0400 != 0 {
                continue;
            }
            let mut perms = meta.permissions();
            if perms.readonly() {
                perms.set_readonly(false);
                std::fs::set_permissions(&dir, perms).ok();
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(m) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if m.file_type().is_symlink() || m.file_attributes() & 0x0400 != 0 {
                    continue;
                }
                let mut p = m.permissions();
                if p.readonly() {
                    p.set_readonly(false);
                    std::fs::set_permissions(&path, p).ok();
                }
                if m.is_dir() {
                    stack.push((path, depth + 1));
                }
            }
        }
    }

    /// Removes `dir` recursively, clearing Windows read-only attributes and retrying briefly
    /// across transient scanner/exit holds.
    pub fn remove_dir(dir: &Path) -> bool {
        let mut cleared = false;
        for _ in 0..40 {
            match std::fs::remove_dir_all(dir) {
                Ok(()) => return true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => {
                    if !cleared {
                        clear_readonly_tree(dir);
                        cleared = true;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        }
        false
    }

    pub(super) fn size_kb(root: &Path) -> u32 {
        fn walk(dir: &Path) -> u64 {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| match e.file_type() {
                    Ok(ft) if ft.is_symlink() => 0,
                    Ok(ft) if ft.is_dir() => walk(&e.path()),
                    Ok(_) => e.metadata().map_or(0, |m| m.len()),
                    Err(_) => 0,
                })
                .sum()
        }
        u32::try_from(walk(root) / 1024).unwrap_or(u32::MAX)
    }
}