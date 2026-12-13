//! Running and staged macOS `.app` bundle inspection, XML & binary `bplist00` `Info.plist`
//! parsing, `AppTranslocation` & writability checks, `codesign`/`spctl` verification,
//! `--stage-warm` + `extra_warm_binaries` pre-warming, archive unpacking, and atomic bundle swaps.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use rune_core::time::now;

use crate::trust::MacTeamPolicy;
use crate::tx::SwapHandle;
use crate::tx::macos as tx_mac;

use super::clone::removexattr_quarantine;

const MAX_PLIST_BYTES: usize = 2 * 1024 * 1024;
const STAGE_WARM_TIMEOUT: Duration = Duration::from_secs(20);

/// Identity metadata read from a macOS `.app` bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleInfo {
    pub path: PathBuf,
    pub id: String,
    pub version: String,
    pub team: Option<String>,
}

/// Outlined rejection message builder to keep hot verify paths compact.
#[cold]
#[inline(never)]
fn rejected(args: fmt::Arguments<'_>) -> String {
    fmt::format(args)
}

/// Builds a macOS `codesign --verify -R` designated requirement matching `bundle_id`, Developer ID
/// anchor, one or more allowed Team IDs, and optional Apple notarization.
fn update_requirement(bundle_id: &str, teams: &[&str], notarized: bool) -> String {
    let team_clause = if teams.len() == 1 {
        format!("certificate leaf[subject.OU] = \"{}\"", teams[0])
    } else {
        let parts: Vec<String> = teams
            .iter()
            .map(|t| format!("certificate leaf[subject.OU] = \"{t}\""))
            .collect();
        format!("({})", parts.join(" or "))
    };
    let base = format!(
        "anchor apple generic and identifier \"{bundle_id}\" and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and {team_clause}"
    );
    if notarized {
        format!("{base} and notarized")
    } else {
        base
    }
}

/// Resolves `<bundle>.app` from an executable path `<bundle>.app/Contents/MacOS/<exe>`.
pub fn bundle_root_from_exe(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name().and_then(|n| n.to_str()) != Some("MacOS") {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name().and_then(|n| n.to_str()) != Some("Contents") {
        return None;
    }
    let app = contents.parent()?;
    (app.extension().and_then(|e| e.to_str()) == Some("app")).then(|| app.to_path_buf())
}

/// Reads `(CFBundleIdentifier, CFBundleShortVersionString)` directly from an XML or binary
/// `bplist00` `Info.plist` natively in Rust without spawning `/usr/libexec/PlistBuddy`.
pub fn read_plist_identity(app: &Path) -> Result<(String, String), String> {
    let plist = app.join("Contents/Info.plist");
    let bytes = std::fs::read(&plist).map_err(|e| format!("could not read Info.plist: {e}"))?;
    if bytes.len() > MAX_PLIST_BYTES {
        return Err("Info.plist exceeds 2 MiB safety limit".to_owned());
    }
    let id = extract_plist_string(&bytes, "CFBundleIdentifier")?
        .ok_or_else(|| "Info.plist has no CFBundleIdentifier".to_owned())?;
    let version = extract_plist_string(&bytes, "CFBundleShortVersionString")?
        .ok_or_else(|| "Info.plist has no CFBundleShortVersionString".to_owned())?;
    Ok((id, version))
}

/// Reads a single top-level `<dict>` string key from an XML or binary `bplist00` `Info.plist`.
pub fn read_plist_string(plist: &Path, key: &str) -> Result<String, String> {
    let bytes = std::fs::read(plist).map_err(|e| format!("could not read Info.plist: {e}"))?;
    if bytes.len() > MAX_PLIST_BYTES {
        return Err("Info.plist exceeds 2 MiB safety limit".to_owned());
    }
    extract_plist_string(&bytes, key)?.ok_or_else(|| format!("Info.plist has no {key}"))
}

fn extract_plist_string(bytes: &[u8], key: &str) -> Result<Option<String>, String> {
    if bytes.starts_with(b"bplist00") {
        return extract_bplist00_string(bytes, key);
    }
    if bytes.starts_with(b"bplist") {
        return Err("unsupported binary plist version".to_owned());
    }
    let text =
        std::str::from_utf8(bytes).map_err(|_| "Info.plist is not valid UTF-8 XML".to_owned())?;
    Ok(extract_xml_plist_string(text, key))
}

/// Pure-Rust Apple `bplist00` top-level dictionary string reader (zero `unsafe`, zero subprocess).
fn extract_bplist00_string(data: &[u8], wanted_key: &str) -> Result<Option<String>, String> {
    if data.len() < 40 {
        return Err("truncated bplist00 file".to_owned());
    }
    let trailer = &data[data.len() - 32..];
    let off_size = trailer[6] as usize;
    let ref_size = trailer[7] as usize;
    if !matches!(off_size, 1 | 2 | 4 | 8) || !matches!(ref_size, 1 | 2 | 4 | 8) {
        return Err("invalid bplist00 integer width".to_owned());
    }
    let num_objects = read_be_u64(&trailer[8..16]) as usize;
    let top_object = read_be_u64(&trailer[16..24]) as usize;
    let offset_table_off = read_be_u64(&trailer[24..32]) as usize;

    let table_bytes = num_objects
        .checked_mul(off_size)
        .ok_or_else(|| "bplist00 offset table overflow".to_owned())?;
    let table_end = offset_table_off
        .checked_add(table_bytes)
        .ok_or_else(|| "bplist00 offset table out of range".to_owned())?;
    if table_end > data.len() - 32 || top_object >= num_objects {
        return Err("bplist00 trailer out of bounds".to_owned());
    }

    let obj_offset = |idx: usize| -> Result<usize, String> {
        if idx >= num_objects {
            return Err("bplist00 object index out of range".to_owned());
        }
        let pos = offset_table_off + idx * off_size;
        let off = read_be_uint(&data[pos..pos + off_size]) as usize;
        if off >= offset_table_off {
            return Err("bplist00 object offset out of range".to_owned());
        }
        Ok(off)
    };

    let top_off = obj_offset(top_object)?;
    let marker = *data
        .get(top_off)
        .ok_or_else(|| "bplist00 top object out of range".to_owned())?;
    if (marker & 0xf0) != 0xd0 {
        return Err("bplist00 root is not a dictionary".to_owned());
    }
    let (pair_count, body_off) = read_bplist_count(data, top_off, marker)?;
    let keys_bytes = pair_count
        .checked_mul(ref_size)
        .ok_or_else(|| "bplist00 dict size overflow".to_owned())?;
    let vals_off = body_off
        .checked_add(keys_bytes)
        .ok_or_else(|| "bplist00 dict offset overflow".to_owned())?;
    let dict_end = vals_off
        .checked_add(keys_bytes)
        .ok_or_else(|| "bplist00 dict end overflow".to_owned())?;
    if dict_end > offset_table_off {
        return Err("bplist00 dict extends past object region".to_owned());
    }

    for i in 0..pair_count {
        let key_ref =
            read_be_uint(&data[body_off + i * ref_size..body_off + (i + 1) * ref_size]) as usize;
        let key_off = obj_offset(key_ref)?;
        if let Some(key_str) = read_bplist_string(data, key_off, offset_table_off)?
            && key_str == wanted_key
        {
            let val_ref =
                read_be_uint(&data[vals_off + i * ref_size..vals_off + (i + 1) * ref_size])
                    as usize;
            let val_off = obj_offset(val_ref)?;
            return read_bplist_string(data, val_off, offset_table_off);
        }
    }
    Ok(None)
}

fn read_be_u64(slice: &[u8]) -> u64 {
    let mut buf = [0u8; 8];
    buf.copy_from_slice(slice);
    u64::from_be_bytes(buf)
}

fn read_be_uint(slice: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in slice {
        val = (val << 8) | u64::from(b);
    }
    val
}

fn read_bplist_count(data: &[u8], off: usize, marker: u8) -> Result<(usize, usize), String> {
    let low = (marker & 0x0f) as usize;
    if low < 0x0f {
        return Ok((low, off + 1));
    }
    let int_marker = *data
        .get(off + 1)
        .ok_or_else(|| "truncated bplist00 length int".to_owned())?;
    if (int_marker & 0xf0) != 0x10 {
        return Err("invalid bplist00 length marker".to_owned());
    }
    let exp = (int_marker & 0x0f) as u32;
    if exp > 3 {
        return Err("oversized bplist00 length int".to_owned());
    }
    let width = 1usize << exp;
    let start = off + 2;
    let end = start + width;
    if end > data.len() {
        return Err("truncated bplist00 length bytes".to_owned());
    }
    let count = usize::try_from(read_be_uint(&data[start..end]))
        .map_err(|_| "bplist00 count overflow".to_owned())?;
    Ok((count, end))
}

fn read_bplist_string(data: &[u8], off: usize, limit: usize) -> Result<Option<String>, String> {
    let marker = *data
        .get(off)
        .ok_or_else(|| "bplist00 string marker out of bounds".to_owned())?;
    let kind = marker & 0xf0;
    if kind == 0x50 {
        let (len, start) = read_bplist_count(data, off, marker)?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "bplist00 ascii string overflow".to_owned())?;
        if end > limit {
            return Err("bplist00 ascii string out of bounds".to_owned());
        }
        let s = std::str::from_utf8(&data[start..end])
            .map_err(|_| "bplist00 ascii string invalid UTF-8".to_owned())?;
        return Ok(Some(s.to_owned()));
    }
    if kind == 0x60 {
        let (chars, start) = read_bplist_count(data, off, marker)?;
        let byte_len = chars
            .checked_mul(2)
            .ok_or_else(|| "bplist00 utf16 string overflow".to_owned())?;
        let end = start
            .checked_add(byte_len)
            .ok_or_else(|| "bplist00 utf16 string overflow".to_owned())?;
        if end > limit {
            return Err("bplist00 utf16 string out of bounds".to_owned());
        }
        let units: Vec<u16> = data[start..end]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        let s =
            String::from_utf16(&units).map_err(|_| "bplist00 utf16 string invalid".to_owned())?;
        return Ok(Some(s));
    }
    Ok(None)
}

/// Minimal top-level `<dict>` string reader for Apple XML property lists.
fn extract_xml_plist_string(xml: &str, wanted_key: &str) -> Option<String> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    let mut dict_depth = 0usize;
    let mut container_depth = 0usize;
    let mut matched_key = false;

    while i < bytes.len() {
        let Some(rel_lt) = xml[i..].find('<') else {
            break;
        };
        i += rel_lt;
        if xml[i..].starts_with("<!--") {
            let end = xml[i + 4..].find("-->")?;
            i += 4 + end + 3;
            continue;
        }
        if xml[i..].starts_with("<?") || xml[i..].starts_with("<!") {
            let end = xml[i + 2..].find('>')?;
            i += 2 + end + 1;
            continue;
        }
        let close_gt = xml[i + 1..].find('>')?;
        let tag_raw = xml[i + 1..i + 1 + close_gt].trim();
        let after_tag = i + 1 + close_gt + 1;
        let self_closing = tag_raw.ends_with('/');
        let closing = tag_raw.starts_with('/');
        let tag_name = tag_raw
            .trim_start_matches('/')
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");

        if closing {
            match tag_name {
                "dict" => {
                    dict_depth = dict_depth.saturating_sub(1);
                    container_depth = container_depth.saturating_sub(1);
                }
                "array" => container_depth = container_depth.saturating_sub(1),
                _ => {}
            }
            i = after_tag;
            continue;
        }

        if !self_closing && (tag_name == "dict" || tag_name == "array") {
            if container_depth == 1 && matched_key {
                matched_key = false;
            }
            if tag_name == "dict" {
                dict_depth += 1;
            }
            container_depth += 1;
            i = after_tag;
            continue;
        }

        if dict_depth == 1 && container_depth == 1 {
            if tag_name == "key" && !self_closing {
                let end_rel = xml[after_tag..].find("</key>")?;
                let key_text = unescape_xml(xml[after_tag..after_tag + end_rel].trim());
                matched_key = key_text == wanted_key;
                i = after_tag + end_rel + "</key>".len();
                continue;
            }
            if matched_key {
                if tag_name == "string" {
                    if self_closing {
                        return Some(String::new());
                    }
                    let end_rel = xml[after_tag..].find("</string>")?;
                    let val = unescape_xml(&xml[after_tag..after_tag + end_rel]);
                    return Some(val.trim().to_owned());
                }
                matched_key = false;
            }
        }
        i = after_tag;
    }
    None
}

fn unescape_xml(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        let Some(semi) = tail.find(';') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let entity = &tail[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Some(ch) = u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Some(ch) = entity[1..].parse::<u32>().ok().and_then(char::from_u32) {
                    out.push(ch);
                } else {
                    out.push('&');
                    out.push_str(entity);
                    out.push(';');
                }
            }
            _ => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    out
}

fn plist_field(plist: &Path, key: &str) -> Result<String, String> {
    if let Ok(val) = read_plist_string(plist, key) {
        return Ok(val);
    }
    let out = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", &format!("Print :{key}")])
        .arg(plist)
        .output()
        .map_err(|e| format!("failed to run PlistBuddy: {e}"))?;
    if !out.status.success() {
        return Err(format!("Info.plist has no {key}"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn team_of(app: &Path) -> Option<String> {
    let out = Command::new("/usr/bin/codesign")
        .args(["--display", "--verbose=4"])
        .arg(app)
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    stdout.lines().chain(stderr.lines()).find_map(|line| {
        let team = line.strip_prefix("TeamIdentifier=")?.trim();
        (team != "not set" && !team.is_empty()).then(|| team.to_owned())
    })
}

/// Reads bundle ID, short version, and Apple signing Team ID (if signed) from `app`.
pub fn bundle_info(app: &Path) -> Result<BundleInfo, String> {
    let (id, version) = match read_plist_identity(app) {
        Ok(pair) => pair,
        Err(_) => {
            let plist = app.join("Contents/Info.plist");
            (
                plist_field(&plist, "CFBundleIdentifier")?,
                plist_field(&plist, "CFBundleShortVersionString")?,
            )
        }
    };
    Ok(BundleInfo {
        path: app.to_path_buf(),
        id,
        version,
        team: team_of(app),
    })
}

/// Probes whether `dir` is writable by creating and immediately removing a hidden temp file.
pub fn probe_writable_dir(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(
        ".rune-update-write-probe-{}-{}",
        std::process::id(),
        tx_mac::next_swap_seq()
    ));
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
        .map_err(|e| format!("{} is not writable: {e}", dir.display()))?;
    drop(file);
    std::fs::remove_file(&probe).ok();
    Ok(())
}

/// Verifies `app` is not running under macOS `AppTranslocation` and that both its parent folder
/// and bundle root are writable by this user.
pub fn check_replaceable(app: &Path, app_name: &str) -> Result<(), String> {
    if app
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Err(format!(
            "Move {app_name} to Applications so it can update itself."
        ));
    }
    let parent = app
        .parent()
        .ok_or_else(|| "App bundle has no parent folder.".to_owned())?;
    probe_writable_dir(parent).map_err(|_| format!("{} is not writable.", parent.display()))?;
    if !Command::new("/bin/test")
        .arg("-w")
        .arg(app)
        .status()
        .is_ok_and(|s| s.success())
    {
        return Err(format!("{} is not writable.", app.display()));
    }
    Ok(())
}

/// Strips `com.apple.quarantine` from the staged bundle root, main executable, and any
/// configured extra warm binaries so fallback or Finder launches never trigger AppTranslocation.
fn strip_quarantine(app: &Path, exe_rel: &Path, extra_warm_binaries: &[String]) {
    removexattr_quarantine(app);
    removexattr_quarantine(&app.join(exe_rel));
    for spec in extra_warm_binaries {
        let (rel, _) = parse_warm_spec(spec);
        let path = app.join(rel);
        if path.is_file() {
            removexattr_quarantine(&path);
        }
    }
}

fn parse_warm_spec(spec: &str) -> (&str, &str) {
    match spec.trim().split_once(' ') {
        Some((rel, arg)) if !arg.trim().is_empty() => (rel.trim(), arg.trim()),
        _ => (spec.trim(), "--version"),
    }
}

/// Runs `<staged.app>/<exe_rel> --stage-warm` and any configured `extra_warm_binaries` in
/// parallel so macOS AMFI/syspolicyd and Metal PSO caches warm during background staging rather
/// than on the critical restart path.
pub fn warm_staged_bundle(app: &Path, exe_rel: &Path, extra_warm_binaries: &[String]) {
    strip_quarantine(app, exe_rel, extra_warm_binaries);
    let exe = app.join(exe_rel);
    let extras: Vec<(PathBuf, String)> = extra_warm_binaries
        .iter()
        .filter_map(|spec| {
            let (rel, arg) = parse_warm_spec(spec);
            let path = app.join(rel);
            path.is_file().then(|| (path, arg.to_owned()))
        })
        .collect();

    if extras.is_empty() {
        first_run_arg(&exe, "--stage-warm");
        return;
    }

    match std::thread::Builder::new()
        .name("updater-extra-warm".into())
        .spawn(move || {
            for (bin, arg) in extras {
                first_run_arg(&bin, &arg);
            }
        }) {
        Ok(handle) => {
            first_run_arg(&exe, "--stage-warm");
            handle.join().ok();
        }
        Err(_) => {
            first_run_arg(&exe, "--stage-warm");
        }
    }
}

fn first_run_arg(exe: &Path, arg: &str) {
    let Ok(mut child) = Command::new(exe)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let start = now();
    while matches!(child.try_wait(), Ok(None)) {
        if now().saturating_duration_since(start) >= STAGE_WARM_TIMEOUT {
            child.kill().ok();
            child.wait().ok();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Unpacks a `.zip` bundle archive using `/usr/bin/ditto -x -k` (preserving symlinks, xattrs,
/// and macOS Mach-O signatures).
pub fn unpack_zip(zip: &Path, into: &Path) -> Result<(), String> {
    let out = Command::new("/usr/bin/ditto")
        .args(["-x", "-k"])
        .arg(zip)
        .arg(into)
        .output()
        .map_err(|e| format!("failed to run ditto: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "could not unpack update archive: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Locates the single non-symlink top-level `.app` directory inside `into`.
pub fn find_app_bundle(into: &Path) -> Result<PathBuf, String> {
    let entries =
        std::fs::read_dir(into).map_err(|e| format!("could not read unpacked dir: {e}"))?;
    let apps: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink())
                && Path::new(&e.file_name())
                    .extension()
                    .and_then(|ext| ext.to_str())
                    == Some("app")
        })
        .map(|e| e.path())
        .collect();
    if apps.len() != 1 {
        return Err(rejected(format_args!(
            "expected 1 .app in update archive, found {}",
            apps.len()
        )));
    }
    apps.into_iter()
        .next()
        .ok_or_else(|| "expected 1 .app in update archive, found 0".to_owned())
}

/// Verifies `app`'s bundle ID, `codesign --verify --strict --deep`, Apple signing Team ID
/// according to `team_policy`, and (when `check_gatekeeper` is true) notarization + `spctl`.
pub fn verify_bundle(
    app: &Path,
    expected_id: &str,
    team_policy: &MacTeamPolicy,
    check_gatekeeper: bool,
) -> Result<(), String> {
    let info = bundle_info(app)?;
    if info.id != expected_id {
        return Err(rejected(format_args!(
            "update bundle ID {} did not match {expected_id}",
            info.id
        )));
    }

    let allowed_teams: Vec<&str> = match team_policy {
        MacTeamPolicy::Disabled => Vec::new(),
        MacTeamPolicy::TeamId(t) => vec![t.as_str()],
        MacTeamPolicy::AnyOf(ts) => ts.iter().map(String::as_str).collect(),
    };

    let mut codesign = Command::new("/usr/bin/codesign");
    codesign.args(["--verify", "--strict", "--deep"]);
    if !allowed_teams.is_empty() {
        codesign.arg(format!(
            "-R={}",
            update_requirement(expected_id, &allowed_teams, check_gatekeeper)
        ));
    }
    let cs = codesign
        .arg(app)
        .output()
        .map_err(|e| format!("failed to run codesign: {e}"))?;
    if !cs.status.success() {
        return Err(rejected(format_args!(
            "update code signature verification failed: {}",
            String::from_utf8_lossy(&cs.stderr).trim()
        )));
    }

    if !allowed_teams.is_empty() {
        let team_ok = info
            .team
            .as_deref()
            .is_some_and(|t| allowed_teams.contains(&t));
        if !team_ok {
            return Err(rejected(format_args!(
                "update signing team {:?} did not match policy {:?}",
                info.team, allowed_teams
            )));
        }
    }

    if check_gatekeeper {
        let gk = Command::new("/usr/sbin/spctl")
            .args(["--assess", "--type", "execute"])
            .arg(app)
            .output()
            .map_err(|e| format!("failed to run spctl: {e}"))?;
        if !gk.status.success() {
            return Err(rejected(format_args!(
                "Gatekeeper rejected update: {}",
                String::from_utf8_lossy(&gk.stderr).trim()
            )));
        }
    }
    Ok(())
}

/// Atomically swaps `staged` into `dest` via [`crate::tx::macos::swap`].
pub fn swap_atomic(staged: &Path, dest: &Path) -> Result<SwapHandle, String> {
    tx_mac::swap(dest, staged).map_err(|e| e.to_string())
}

/// Like [`swap_atomic`], returning a typed [`crate::store::ApplyFailureKind`] so failed rollbacks
/// and verification rejections are never collapsed into `MechanismBlocked`.
pub fn swap_atomic_typed(
    staged: &Path,
    dest: &Path,
) -> Result<SwapHandle, (crate::store::ApplyFailureKind, String)> {
    tx_mac::swap(dest, staged).map_err(|e| {
        let kind = match e.kind() {
            crate::model::UpdateErrorKind::RollbackFailed(_) => {
                crate::store::ApplyFailureKind::RollbackFailed
            }
            crate::model::UpdateErrorKind::Verification(_) => {
                crate::store::ApplyFailureKind::VerificationFailed
            }
            _ => crate::store::ApplyFailureKind::MechanismBlocked,
        };
        (kind, e.to_string())
    })
}

/// Reverses an uncommitted swap via [`crate::tx::macos::rollback`].
pub fn rollback_swap(swapped: &SwapHandle) -> Result<(), String> {
    tx_mac::rollback(swapped).map_err(|e| e.to_string())
}

/// Synchronous atomic swap + immediate cleanup of the displaced bundle.
pub fn swap(staged: &Path, dest: &Path) -> Result<(), String> {
    let swapped = swap_atomic(staged, dest)?;
    tx_mac::commit(&swapped).map_err(|e| e.to_string())
}
