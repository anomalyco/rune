//! Windows shell Known Folder lookups and shell association change notifications.

use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_LocalAppData,
    FOLDERID_Profile, FOLDERID_ProgramFiles, FOLDERID_Programs, FOLDERID_RoamingAppData,
    FOLDERID_UserProgramFiles, FOLDERID_Windows, KF_FLAG_DEFAULT, KF_FLAG_DONT_VERIFY,
    KNOWN_FOLDER_FLAG, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, SHGetKnownFolderPath,
};
use windows_sys::core::{GUID, PWSTR};

#[allow(unsafe_code)]
fn known_with(id: &GUID, flags: KNOWN_FOLDER_FLAG) -> Option<PathBuf> {
    let mut path: PWSTR = ptr::null_mut();
    // SAFETY: `SHGetKnownFolderPath` allocates a NUL-terminated wide string freed once via
    // `CoTaskMemFree` whenever a non-null pointer is returned.
    unsafe {
        let hr = SHGetKnownFolderPath(id, flags as u32, ptr::null_mut(), &raw mut path);
        if hr < 0 || path.is_null() {
            if !path.is_null() {
                CoTaskMemFree(path.cast());
            }
            return None;
        }
        let mut len = 0usize;
        while *path.add(len) != 0 {
            len += 1;
        }
        let out = String::from_utf16(std::slice::from_raw_parts(path, len))
            .ok()
            .map(PathBuf::from);
        CoTaskMemFree(path.cast());
        out
    }
}

fn known(id: &GUID) -> Option<PathBuf> {
    known_with(id, KF_FLAG_DEFAULT)
}

fn known_unverified(id: &GUID) -> Option<PathBuf> {
    known_with(id, KF_FLAG_DONT_VERIFY)
}

fn env_dir(name: &str) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os(name)?);
    dir.is_absolute().then_some(dir)
}

/// `%LOCALAPPDATA%\Programs`, where per-user applications install.
pub fn user_programs() -> Option<PathBuf> {
    known_unverified(&FOLDERID_UserProgramFiles)
        .or_else(|| known_unverified(&FOLDERID_LocalAppData).map(|dir| dir.join("Programs")))
        .or_else(|| env_dir("LOCALAPPDATA").map(|dir| dir.join("Programs")))
        .or_else(|| {
            known_unverified(&FOLDERID_Profile).map(|dir| dir.join(r"AppData\Local\Programs"))
        })
        .or_else(|| env_dir("USERPROFILE").map(|dir| dir.join(r"AppData\Local\Programs")))
}

/// Start menu `Programs` folder.
pub fn programs() -> Option<PathBuf> {
    known(&FOLDERID_Programs)
}

/// User Desktop folder.
pub fn desktop() -> Option<PathBuf> {
    known(&FOLDERID_Desktop)
}

/// User Documents folder.
pub fn documents() -> Option<PathBuf> {
    known_unverified(&FOLDERID_Documents)
        .or_else(|| known_unverified(&FOLDERID_Profile).map(|dir| dir.join("Documents")))
        .or_else(|| env_dir("USERPROFILE").map(|dir| dir.join("Documents")))
}

/// User Downloads folder.
pub fn downloads() -> Option<PathBuf> {
    known(&FOLDERID_Downloads)
}

/// User profile home directory (shortcut working directory so no process pins the install folder).
pub fn profile() -> Option<PathBuf> {
    known(&FOLDERID_Profile)
}

/// Taskbar pinned shortcuts directory.
pub fn taskbar_pins() -> Option<PathBuf> {
    Some(
        known(&FOLDERID_RoamingAppData)?
            .join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"),
    )
}

/// `%LOCALAPPDATA%` as reported by the shell.
pub fn local_app_data() -> Option<PathBuf> {
    known(&FOLDERID_LocalAppData)
}

/// `%APPDATA%` as reported by the shell.
pub fn roaming_app_data() -> Option<PathBuf> {
    known(&FOLDERID_RoamingAppData)
}

/// Standard user/system folders that an installer or uninstaller must never replace or remove.
pub fn protected_folders() -> Vec<PathBuf> {
    let user_programs = known_unverified(&FOLDERID_UserProgramFiles)
        .or_else(|| known_unverified(&FOLDERID_LocalAppData).map(|dir| dir.join("Programs")));
    [
        &FOLDERID_Profile,
        &FOLDERID_LocalAppData,
        &FOLDERID_RoamingAppData,
        &FOLDERID_ProgramFiles,
        &FOLDERID_Windows,
        &FOLDERID_Desktop,
        &FOLDERID_Documents,
        &FOLDERID_Downloads,
        &FOLDERID_Programs,
    ]
    .into_iter()
    .filter_map(known_unverified)
    .chain(user_programs)
    .collect()
}

/// Notifies Windows Explorer that URL protocol or shortcut associations changed.
#[allow(unsafe_code)]
pub fn associations_changed() {
    // SAFETY: `SHCNE_ASSOCCHANGED` takes no item pointers.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, ptr::null(), ptr::null()) };
}
