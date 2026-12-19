//! Platform-independent Android share-sheet planner (`Tx::share`), intent MIME folding,
//! `RuneShareProvider` token-store mirror, and JNI result decoding.
//!
//! Kept strictly free of `unsafe` code (`#![forbid(unsafe_code)]`) and Android SDK types so
//! payload combination, file validation, display-name sanitization, MIME folding, token-store
//! lookup/eviction, and result decoding compile and run on every host test target.

#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::runtime::{RuntimeCore, Waker};
use crate::share::{Reply, Share, ShareError, ShareResult};

use super::super::picker::extension_to_mime;

/// Process-wide monotonic share request ID generator so IDs stay unique across replacement hosts.
static NEXT_SHARE_ID: AtomicU64 = AtomicU64::new(1);

/// Allocates the next non-zero, process-wide unique Android share request ID.
pub(crate) fn next_share_id() -> u64 {
    loop {
        let id = NEXT_SHARE_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

/// Upper bound on files accepted in a single Android share request (matches incoming share).
pub(crate) const MAX_SHARED_FILES: usize = super::super::incoming_share::MAX_SHARED_FILES;

/// Maximum entries retained in `RuneShareProvider`'s bounded FIFO token table.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const MAX_TOKEN_STORE_ENTRIES: usize = 512;

/// Authority suffix appended to the host app's `packageName` for `RuneShareProvider`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const AUTHORITY_SUFFIX: &str = ".rune.share";

/// Leading URI path segment (`content://<pkg>.rune.share/file/<token>/<displayName>`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const SHARE_PATH_PREFIX: &str = "file";

/// Base `Activity.startActivityForResult` request code used by `RuneActivity` for share choosers.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const REQUEST_CODE_SHARE: i32 = 0x5258;

/// Number of rotating request-code slots (`0x5258..0x525F`) so late results never collide.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const REQUEST_CODE_SHARE_COUNT: i32 = 8;

/// Wire status sent by `RuneView.nativeShareResult` when the user picked a chooser target.
pub(crate) const STATUS_CHOSEN: i32 = 0;

/// Wire status sent by `RuneView.nativeShareResult` when the chooser was dismissed or unreported.
pub(crate) const STATUS_DISMISSED: i32 = 1;

/// Wire status sent by `RuneView.nativeShareResult` when launching or preparing the share failed.
pub(crate) const STATUS_FAILED: i32 = 2;

/// Wire status sent by `RuneView.nativeShareResult` when another share sheet is already active.
pub(crate) const STATUS_BUSY: i32 = 3;

const DEFAULT_DISPLAY_NAME: &str = "file";
const DEFAULT_MIME: &str = "application/octet-stream";

/// Android intent action selected for a share payload.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShareIntentAction {
    /// `Intent.ACTION_SEND` (zero or one file).
    Send,
    /// `Intent.ACTION_SEND_MULTIPLE` (two or more files).
    SendMultiple,
}

/// Verified file metadata returned by [`plan_share_with`]'s filesystem inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ValidatedFile {
    pub(crate) canonical_path: String,
    pub(crate) canonical_name: Option<String>,
}

/// One validated file ready to hand to `RuneShareProvider` over JNI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlannedFile {
    pub(crate) canonical_path: String,
    pub(crate) display_name: String,
    /// Lowercase MIME hint derived from the file extension, or `""` when unrecognized so Kotlin's
    /// `MimeTypeMap` gets a second chance before falling back to `application/octet-stream`.
    pub(crate) mime_hint: String,
}

/// Validated Android share payload ready to pass to `dev.rune.RuneView.startShare`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharePlan {
    pub(crate) title: Option<String>,
    pub(crate) extra_text: Option<String>,
    pub(crate) files: Vec<PlannedFile>,
}

/// Pending Android share request tagged with its `PageStack`-assigned correlation ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ShareRequest {
    pub(crate) id: u64,
    pub(crate) plan: SharePlan,
}

/// Outcome of polling `RuntimeCore` for a pending share on Android.
pub(crate) enum ShareStep {
    /// No new share is waiting to be shown.
    None,
    /// A valid share was claimed; register `Reply` on `PageStack` and launch `SharePlan` via JNI.
    Launch(SharePlan, Reply),
    /// A share failed host validation and was already answered with `Err(ShareError::Failed)`.
    Refused,
}

/// Claims the next pending share from `rt`, validates its payload and files, and either returns
/// [`ShareStep::Launch`] or answers `Err(ShareError::Failed)` immediately without calling JNI.
pub(crate) fn take_share(rt: &mut RuntimeCore, wake: Waker) -> ShareStep {
    let Some(shown) = rt.take_share(wake) else {
        return ShareStep::None;
    };
    match plan_share(&shown.share) {
        Ok(plan) => ShareStep::Launch(plan, shown.reply),
        Err(msg) => {
            shown.reply.send(Err(ShareError::Failed(msg)));
            ShareStep::Refused
        }
    }
}

/// Validates `share` against the local filesystem and builds a [`SharePlan`].
pub(crate) fn plan_share(share: &Share) -> Result<SharePlan, String> {
    plan_share_with(share, validate_real_file)
}

/// Validates `share` using `inspect` to canonicalize and open each file path.
pub(crate) fn plan_share_with<F>(share: &Share, mut inspect: F) -> Result<SharePlan, String>
where
    F: FnMut(&Path) -> Result<ValidatedFile, String>,
{
    if share.files.len() > MAX_SHARED_FILES {
        return Err(format!(
            "cannot share more than {MAX_SHARED_FILES} files at once"
        ));
    }
    if share.title.as_deref().is_some_and(|s| s.contains('\0')) {
        return Err("share title contains a NUL byte".into());
    }
    if share.text.as_deref().is_some_and(|s| s.contains('\0')) {
        return Err("share text contains a NUL byte".into());
    }
    if share.url.as_deref().is_some_and(|s| s.contains('\0')) {
        return Err("share URL contains a NUL byte".into());
    }

    let title = share
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let text = share.text.as_deref().filter(|s| !s.is_empty());
    let url = share.url.as_deref().filter(|s| !s.is_empty());
    let extra_text = match (text, url) {
        (Some(t), Some(u)) => Some(format!("{t}\n{u}")),
        (Some(t), None) => Some(t.to_owned()),
        (None, Some(u)) => Some(u.to_owned()),
        (None, None) => None,
    };

    let mut files = Vec::with_capacity(share.files.len());
    for raw in &share.files {
        let os = raw.as_os_str();
        if os.is_empty() {
            return Err("shared file path cannot be empty".into());
        }
        if os.as_encoded_bytes().contains(&0) {
            return Err("shared file path contains a NUL byte".into());
        }
        let validated = inspect(raw)?;
        if validated.canonical_path.is_empty() {
            return Err("resolved shared file path cannot be empty".into());
        }
        if validated.canonical_path.contains('\0') {
            return Err("resolved shared file path contains a NUL byte".into());
        }
        let raw_name = raw.file_name().map(|n| n.to_string_lossy().into_owned());
        let display_name =
            sanitize_display_name(raw_name.as_deref(), validated.canonical_name.as_deref());
        let ext = Path::new(&display_name)
            .extension()
            .or_else(|| {
                validated
                    .canonical_name
                    .as_deref()
                    .and_then(|n| Path::new(n).extension())
            })
            .and_then(|e| e.to_str());
        let mime_hint = ext
            .and_then(extension_to_mime)
            .map_or_else(String::new, str::to_owned);
        files.push(PlannedFile {
            canonical_path: validated.canonical_path,
            display_name,
            mime_hint,
        });
    }

    if extra_text.is_none() && files.is_empty() {
        return Err("nothing to share".into());
    }

    Ok(SharePlan {
        title,
        extra_text,
        files,
    })
}

fn validate_real_file(raw: &Path) -> Result<ValidatedFile, String> {
    let canonical = std::fs::canonicalize(raw)
        .map_err(|e| format!("cannot resolve shared file {}: {e}", raw.display()))?;
    let meta = std::fs::metadata(&canonical)
        .map_err(|e| format!("cannot inspect shared file {}: {e}", raw.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "shared path is not a regular file: {}",
            raw.display()
        ));
    }
    drop(
        std::fs::File::open(&canonical)
            .map_err(|e| format!("cannot open shared file {}: {e}", raw.display()))?,
    );
    let canonical_path = canonical
        .to_str()
        .ok_or_else(|| {
            format!(
                "shared file path is not valid UTF-8: {}",
                canonical.display()
            )
        })?
        .to_owned();
    let canonical_name = canonical
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    Ok(ValidatedFile {
        canonical_path,
        canonical_name,
    })
}

/// Sanitizes `primary` (falling back to `fallback`, then `"file"`), stripping control characters
/// and path separators and rejecting `.` and `..`.
pub(crate) fn sanitize_display_name(primary: Option<&str>, fallback: Option<&str>) -> String {
    primary
        .and_then(clean_name)
        .or_else(|| fallback.and_then(clean_name))
        .unwrap_or_else(|| DEFAULT_DISPLAY_NAME.to_owned())
}

fn clean_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| !c.is_control() && c != '/' && c != '\\')
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Computes the Android intent action and `Intent.setType` MIME string for resolved file MIMEs.
///
/// Mirrors `RuneShare.kt`: 0 files -> `SEND` + `text/plain`; 1 file -> `SEND` + concrete MIME
/// (or `application/octet-stream`); 2+ files -> `SEND_MULTIPLE` + shared exact MIME or `*/*`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn resolve_intent_mime(mimes: &[&str]) -> (ShareIntentAction, String) {
    match mimes {
        [] => (ShareIntentAction::Send, "text/plain".into()),
        [only] => {
            let mime = if only.is_empty() { DEFAULT_MIME } else { *only };
            (ShareIntentAction::Send, mime.to_owned())
        }
        [first, rest @ ..] => {
            let first = if first.is_empty() {
                DEFAULT_MIME
            } else {
                *first
            };
            let uniform = rest
                .iter()
                .all(|&m| (if m.is_empty() { DEFAULT_MIME } else { m }) == first);
            let mime = if uniform { first } else { "*/*" };
            (ShareIntentAction::SendMultiple, mime.to_owned())
        }
    }
}

/// Decodes a `RuneView.nativeShareResult(requestId, status, value)` callback into [`ShareResult`].
pub(crate) fn decode_share_result(status: i32, value: Option<String>) -> ShareResult {
    match status {
        STATUS_CHOSEN => Ok(value.filter(|s| !s.is_empty())),
        STATUS_DISMISSED => Ok(None),
        STATUS_BUSY => Err(ShareError::Busy),
        STATUS_FAILED => Err(ShareError::Failed(
            value
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Android share sheet failed".into()),
        )),
        other => Err(ShareError::Failed(format!(
            "unknown Android share result status: {other}"
        ))),
    }
}

/// Host-side mirror of `RuneShareProvider`'s registered file entry.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TokenEntry {
    pub(crate) token: String,
    pub(crate) canonical_path: String,
    pub(crate) display_name: String,
    pub(crate) mime: String,
    pub(crate) size: u64,
    pub(crate) is_file: bool,
}

/// Error returned by [`TokenStore::open`], matching `RuneShareProvider.openFile`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenOpenError {
    /// Mode was anything other than `"r"` (`SecurityException`).
    ReadOnly,
    /// URI authority/segments/token/display name did not match a live regular file.
    NotFound,
}

/// One projected cell returned by [`TokenStore::query`], matching `RuneShareProvider.query`.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum QueryValue {
    Text(String),
    Int(u64),
    Null,
}

/// Bounded FIFO mirror of `RuneShareProvider`'s opaque-token store for off-device unit tests.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct TokenStore {
    authority: String,
    entries: VecDeque<TokenEntry>,
}

#[cfg_attr(not(test), allow(dead_code))]
impl TokenStore {
    pub(crate) fn new(package_name: &str) -> Self {
        Self {
            authority: format!("{package_name}{AUTHORITY_SUFFIX}"),
            entries: VecDeque::new(),
        }
    }

    pub(crate) fn authority(&self) -> &str {
        &self.authority
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn register(
        &mut self,
        token: impl Into<String>,
        canonical_path: impl Into<String>,
        display_name: impl Into<String>,
        mime: impl Into<String>,
        size: u64,
        is_file: bool,
    ) -> String {
        let token = token.into();
        let display_name = display_name.into();
        self.entries.retain(|e| e.token != token);
        while self.entries.len() >= MAX_TOKEN_STORE_ENTRIES {
            self.entries.pop_front();
        }
        let uri = format!(
            "content://{}/{SHARE_PATH_PREFIX}/{token}/{display_name}",
            self.authority
        );
        self.entries.push_back(TokenEntry {
            token,
            canonical_path: canonical_path.into(),
            display_name,
            mime: mime.into(),
            size,
            is_file,
        });
        uri
    }

    pub(crate) fn resolve(&self, authority: &str, segments: &[&str]) -> Option<&TokenEntry> {
        if authority != self.authority {
            return None;
        }
        let [prefix, token, display_name] = segments else {
            return None;
        };
        if *prefix != SHARE_PATH_PREFIX {
            return None;
        }
        self.entries
            .iter()
            .find(|e| e.token == *token && e.display_name == *display_name && e.is_file)
    }

    pub(crate) fn open(
        &self,
        authority: &str,
        segments: &[&str],
        mode: &str,
    ) -> Result<&TokenEntry, TokenOpenError> {
        if mode != "r" {
            return Err(TokenOpenError::ReadOnly);
        }
        self.resolve(authority, segments)
            .ok_or(TokenOpenError::NotFound)
    }

    pub(crate) fn query(
        &self,
        authority: &str,
        segments: &[&str],
        projection: Option<&[&str]>,
    ) -> Option<Vec<QueryValue>> {
        let entry = self.resolve(authority, segments)?;
        let cols = projection
            .filter(|p| !p.is_empty())
            .unwrap_or(&["_display_name", "_size"]);
        Some(
            cols.iter()
                .map(|&col| match col {
                    "_display_name" => QueryValue::Text(entry.display_name.clone()),
                    "_size" => QueryValue::Int(entry.size),
                    _ => QueryValue::Null,
                })
                .collect(),
        )
    }
}
