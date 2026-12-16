//! xdg-desktop-portal FileChooser over `rune-dbus`. Each dialog runs on a short-lived dedicated
//! `"rune-file-dialog"` thread so any executor can poll it, the event loop never blocks, and
//! `open_path` never queues behind a modal picker. Dropping [`DialogFuture`] fires a `Wakeup` FD
//! that cancels the in-flight portal `Request` and calls `Request.Close`.

use super::{
    DialogAnswer, DialogOutcome, FileDialogChoice, FileDialogChoiceResult, FileDialogError,
    FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogResult,
    SaveFileDialogResult, default_checked_ids,
};
use super::portal_format::{
    ChoiceOption, Filter, accept_label, checked_from_choices, choices, filters, filters_indexed,
    outcome, outcome_many, outcome_save, parent_window, path_bytes,
};
use crate::platform::portal::{self, CancelToken, RequestError, RequestTimeouts};
use rune_dbus::{Connection, Error, Signature, Value, VarDict};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

const INTERFACE: &str = "org.freedesktop.portal.FileChooser";
/// Connecting, D-Bus activation of the portal and the method call. The user's choice itself
/// has no timeout.
const RPC_TIMEOUT: Duration = Duration::from_secs(30);

#[cold]
#[inline(never)]
fn unavailable() -> FileDialogError {
    FileDialogError("no XDG desktop portal FileChooser is available".into())
}

#[cold]
#[inline(never)]
fn dbus_error(e: Error) -> FileDialogError {
    if portal::is_unavailable(&e) {
        return unavailable();
    }
    FileDialogError(e.to_string())
}

fn encode_filter(filter: Filter) -> Value {
    let (name, patterns) = filter;
    let encoded_patterns = patterns
        .into_iter()
        .map(|(kind, pat)| Value::Struct(vec![Value::U32(kind), Value::Str(pat)]))
        .collect();
    Value::Struct(vec![
        Value::Str(name),
        Value::Array(Signature::from_static("(us)"), encoded_patterns),
    ])
}

fn encode_filters(items: Vec<Filter>) -> Value {
    Value::Array(
        Signature::from_static("(sa(us))"),
        items.into_iter().map(encode_filter).collect(),
    )
}

fn encode_choices(items: Vec<ChoiceOption>) -> Value {
    let encoded = items
        .into_iter()
        .map(|(id, label, opts, initial)| {
            let encoded_opts = opts
                .into_iter()
                .map(|(k, v)| Value::Struct(vec![Value::Str(k), Value::Str(v)]))
                .collect();
            Value::Struct(vec![
                Value::Str(id),
                Value::Str(label),
                Value::Array(Signature::from_static("(ss)"), encoded_opts),
                Value::Str(initial),
            ])
        })
        .collect();
    Value::Array(Signature::from_static("(ssa(ss)s)"), encoded)
}

fn request_options(
    kind: FileDialogKind,
    multiple: bool,
    options: &FileDialogOptions,
    token: &str,
) -> HashMap<&'static str, Value> {
    let mut map = HashMap::from([("handle_token", Value::from(token)), ("modal", Value::from(true))]);
    let filters = filters(options);
    if !filters.is_empty() && kind != FileDialogKind::Folder {
        map.insert("filters", encode_filters(filters));
    }
    if let Some(bytes) = options.directory.as_deref().and_then(path_bytes) {
        map.insert("current_folder", Value::Bytes(bytes));
    }
    if multiple && matches!(kind, FileDialogKind::Open | FileDialogKind::Folder) {
        map.insert("multiple", Value::from(true));
    }
    if kind == FileDialogKind::Folder {
        map.insert("directory", Value::from(true));
    }
    if kind == FileDialogKind::Save
        && let Some(name) = options.file_name.as_deref().filter(|s| !s.is_empty())
    {
        map.insert("current_name", Value::from(name));
    }
    if let Some(label) = accept_label(options) {
        map.insert("accept_label", Value::from(label));
    }
    let dialog_choices = choices(options);
    if !dialog_choices.is_empty() {
        map.insert("choices", encode_choices(dialog_choices));
    }
    map
}

/// A reply's `uris`, empty when absent or mistyped.
fn uris(results: &VarDict) -> Vec<String> {
    results
        .get("uris")
        .and_then(|v| Vec::<String>::try_from(v.clone()).ok())
        .unwrap_or_default()
}

/// A reply's `current_filter` (`(sa(us))`), `None` when absent or mistyped.
fn current_filter(results: &VarDict) -> Option<Filter> {
    let [Value::Str(name), Value::Array(sig, items)] = results.get("current_filter")?.as_struct()?
    else {
        return None;
    };
    if sig.as_str() != "(us)" {
        return None;
    }
    let mut patterns = Vec::with_capacity(items.len());
    for item in items {
        let [Value::U32(kind), Value::Str(pat)] = item.as_struct()? else {
            return None;
        };
        patterns.push((*kind, pat.clone()));
    }
    Some((name.clone(), patterns))
}

/// A reply's `choices` (`a(ss)`), empty when absent or mistyped.
fn reply_choices(results: &VarDict) -> Vec<(String, String)> {
    let Some((sig, items)) = results.get("choices").and_then(Value::as_array) else {
        return Vec::new();
    };
    if sig.as_str() != "(ss)" {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some([Value::Str(k), Value::Str(v)]) = item.as_struct() else {
            return Vec::new();
        };
        out.push((k.clone(), v.clone()));
    }
    out
}

struct Slot {
    outcome: Option<DialogOutcome>,
    waker: Option<Waker>,
}

fn complete_slot(slot: &Mutex<Slot>, outcome: DialogOutcome) {
    let waker = {
        let mut guard = crate::sync::lock_unpoisoned(slot);
        guard.outcome = Some(outcome);
        guard.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

struct DialogFuture {
    slot: Arc<Mutex<Slot>>,
    cancel: Arc<CancelToken>,
    done: bool,
}

impl Future for DialogFuture {
    type Output = DialogOutcome;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = crate::sync::lock_unpoisoned(&self.slot);
        if let Some(outcome) = slot.outcome.take() {
            drop(slot);
            self.done = true;
            return Poll::Ready(outcome);
        }
        slot.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Drop for DialogFuture {
    fn drop(&mut self) {
        if !self.done {
            self.cancel.cancel();
        }
    }
}

pub(super) async fn show(kind: FileDialogKind, options: FileDialogOptions) -> FileDialogResult {
    show_outcome(kind, false, options).await.map(DialogAnswer::into_single)
}

pub(super) async fn show_files(options: FileDialogOptions) -> FileDialogFilesResult {
    show_outcome(FileDialogKind::Open, true, options).await.map(DialogAnswer::into_many)
}

pub(super) async fn show_folders(options: FileDialogOptions) -> FileDialogFilesResult {
    show_outcome(FileDialogKind::Folder, true, options).await.map(DialogAnswer::into_many)
}

pub(super) async fn show_save(options: FileDialogOptions) -> SaveFileDialogResult {
    show_outcome(FileDialogKind::Save, false, options)
        .await
        .map(DialogAnswer::into_save_choice)
}

pub(super) async fn show_choice(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> FileDialogChoiceResult {
    let defaults = default_checked_ids(&options.checkboxes);
    let multiple = multiple && kind != FileDialogKind::Save;
    show_outcome(kind, multiple, options)
        .await
        .map(|ans| ans.into_choice(multiple, &defaults))
}

async fn show_outcome_with_parent(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    parent: String,
) -> DialogOutcome {
    let cancel = Arc::new(CancelToken::new().map_err(|e| FileDialogError(e.to_string()))?);
    let slot = Arc::new(Mutex::new(Slot { outcome: None, waker: None }));
    let worker_slot = Arc::clone(&slot);
    let worker_cancel = Arc::clone(&cancel);
    std::thread::Builder::new()
        .name("rune-file-dialog".into())
        .spawn(move || run(kind, multiple, options, parent, worker_slot, worker_cancel))
        .map_err(|e| FileDialogError(e.to_string()))?;
    DialogFuture { slot, cancel, done: false }.await
}

pub(super) async fn show_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> DialogOutcome {
    let wayland = crate::platform::wayland::foreign::wire::parent();
    let parent = parent_window(super::presenter::focused_x11_parent(), wayland.as_deref());
    show_outcome_with_parent(kind, multiple, options, parent).await
}

/// Presents a standalone portal FileChooser with an empty `parent_window` (`""`) so a floating
/// overlay never attaches the dialog to (or raises/unminimizes) a background main window.
pub(super) async fn show_standalone_outcome(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
) -> DialogOutcome {
    show_outcome_with_parent(kind, multiple, options, standalone_parent_window()).await
}

fn standalone_parent_window() -> String {
    String::new()
}

fn run(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    parent: String,
    slot: Arc<Mutex<Slot>>,
    cancel: Arc<CancelToken>,
) {
    if cancel.is_cancelled() {
        return;
    }
    let token = portal::next_token("file_dialog");
    let conn = match Connection::session_timeout(RPC_TIMEOUT) {
        Ok(conn) => conn,
        Err(Error::TimedOut) => {
            complete_slot(&slot, Err(FileDialogError("file dialog portal timed out".into())));
            return;
        }
        Err(_) => {
            complete_slot(&slot, Err(unavailable()));
            return;
        }
    };
    if cancel.is_cancelled() {
        conn.close();
        return;
    }
    portal::register_app_id(&conn);

    // A folder is OpenFile's `directory` choice (portal version 3).
    let method = match kind {
        FileDialogKind::Open | FileDialogKind::Folder => "OpenFile",
        FileDialogKind::Save => "SaveFile",
    };
    let sent_filters = if kind == FileDialogKind::Save { filters_indexed(&options) } else { Vec::new() };
    let body = (parent.as_str(), options.title.as_str(), request_options(kind, multiple, &options, &token));
    let response = portal::request(
        &conn,
        INTERFACE,
        &token,
        method,
        &body,
        RequestTimeouts { rpc: RPC_TIMEOUT, response: None },
        Some(&cancel),
    );
    conn.close();
    match response {
        Ok((status, results)) => {
            let reply_uris = uris(&results);
            let reply_checked = checked_from_choices(&options, &reply_choices(&results));
            let answer = if multiple && matches!(kind, FileDialogKind::Open | FileDialogKind::Folder) {
                outcome_many(status, &reply_uris).map(|opt| {
                    opt.map_or(DialogAnswer::Many(None), |paths| {
                        DialogAnswer::Choice(Some(FileDialogChoice {
                            paths,
                            filter_index: None,
                            checked: reply_checked,
                        }))
                    })
                })
            } else if kind == FileDialogKind::Save {
                let selected = current_filter(&results);
                outcome_save(status, &reply_uris, selected.as_ref(), &sent_filters).map(|opt| {
                    opt.map_or(DialogAnswer::Saved(None), |c| {
                        DialogAnswer::Choice(Some(FileDialogChoice {
                            paths: vec![c.path],
                            filter_index: c.filter_index,
                            checked: reply_checked,
                        }))
                    })
                })
            } else {
                outcome(status, &reply_uris).map(|opt| {
                    opt.map_or(DialogAnswer::Single(None), |path| {
                        DialogAnswer::Choice(Some(FileDialogChoice {
                            paths: vec![path],
                            filter_index: None,
                            checked: reply_checked,
                        }))
                    })
                })
            };
            complete_slot(&slot, answer);
        }
        Err(RequestError::Cancelled) => {}
        Err(RequestError::Dbus(e)) => complete_slot(&slot, Err(dbus_error(e))),
        Err(RequestError::Unavailable) => complete_slot(&slot, Err(unavailable())),
        Err(RequestError::TimedOut) => {
            complete_slot(&slot, Err(FileDialogError("file dialog portal timed out".into())));
        }
        Err(RequestError::Disconnected) => {
            complete_slot(&slot, Err(FileDialogError("file dialog portal disconnected".into())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn reply_uris_are_read_from_the_results_map() {
        let list = vec!["file:///tmp/a%20b".to_string(), "file:///tmp/c".to_string()];
        let results = VarDict::from([("uris".to_string(), Value::from(list.clone()))]);
        assert_eq!(uris(&results), list);
        assert_eq!(outcome(0, &uris(&results)).unwrap(), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(
            outcome_many(0, &uris(&results)).unwrap(),
            Some(vec![PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")])
        );
        assert!(uris(&VarDict::new()).is_empty());
        let mistyped = VarDict::from([("uris".to_string(), Value::from(7u32))]);
        assert!(uris(&mistyped).is_empty());

        let filter: Filter = ("DXF".to_string(), vec![(0u32, "*.[dD][xX][fF]".to_string())]);
        let with_filter = VarDict::from([
            ("uris".to_string(), Value::from(vec!["file:///tmp/out".to_string()])),
            ("current_filter".to_string(), encode_filter(filter.clone())),
        ]);
        assert_eq!(current_filter(&with_filter), Some(filter));
        assert_eq!(current_filter(&VarDict::new()), None);
        let bad_filter = VarDict::from([("current_filter".to_string(), Value::from("DXF"))]);
        assert_eq!(current_filter(&bad_filter), None);

        let opts = FileDialogOptions::new().filter("HRT", &["hrt"]).filter("DXF", &["dxf"]);
        let sent = filters_indexed(&opts);
        let selected = current_filter(&with_filter);
        assert_eq!(
            outcome_save(0, &uris(&with_filter), selected.as_ref(), &sent).unwrap(),
            Some(super::super::SaveFileChoice { path: PathBuf::from("/tmp/out"), filter_index: Some(1) })
        );
    }

    #[test]
    fn options_carry_token_filters_folder_multiple_and_save_name() {
        let options = FileDialogOptions {
            title: "Import".into(),
            directory: Some("/home/a/Downloads".into()),
            file_name: Some("export.csv".into()),
            ..Default::default()
        }
        .filter("Exports", &["csv"]);
        let expected_filters = encode_filters(vec![(
            "Exports".to_string(),
            vec![(0u32, "*.[cC][sS][vV]".to_string())],
        )]);
        let open = request_options(FileDialogKind::Open, false, &options, "t1");
        assert_eq!(open.get("handle_token"), Some(&Value::from("t1")));
        assert_eq!(open.get("filters"), Some(&expected_filters));
        assert_eq!(open.get("current_folder"), Some(&Value::Bytes(b"/home/a/Downloads\0".to_vec())));
        assert!(!open.contains_key("current_name"));
        assert!(!open.contains_key("directory"));
        assert!(!open.contains_key("multiple"));
        let open_many = request_options(FileDialogKind::Open, true, &options, "t5");
        assert_eq!(open_many.get("multiple"), Some(&Value::from(true)));
        assert_eq!(open_many.get("filters"), Some(&expected_filters));
        assert_eq!(open_many.get("current_folder"), Some(&Value::Bytes(b"/home/a/Downloads\0".to_vec())));
        assert!(!open_many.contains_key("current_name"));
        assert!(!open_many.contains_key("directory"));
        let allow_dirs = options.clone().allow_directories(true);
        let open_allow_dirs = request_options(FileDialogKind::Open, true, &allow_dirs, "t6");
        assert!(!open_allow_dirs.contains_key("directory"));
        let folder = request_options(FileDialogKind::Folder, false, &options, "t4");
        assert_eq!(folder.get("directory"), Some(&Value::from(true)));
        assert!(!folder.contains_key("filters"));
        assert!(!folder.contains_key("multiple"));
        assert_eq!(folder.get("current_folder"), Some(&Value::Bytes(b"/home/a/Downloads\0".to_vec())));
        let folder_many = request_options(FileDialogKind::Folder, true, &options, "t4m");
        assert_eq!(folder_many.get("directory"), Some(&Value::from(true)));
        assert_eq!(folder_many.get("multiple"), Some(&Value::from(true)));
        assert!(!folder_many.contains_key("filters"));
        assert!(!folder_many.contains_key("current_name"));
        assert_eq!(folder_many.get("current_folder"), Some(&Value::Bytes(b"/home/a/Downloads\0".to_vec())));
        let save = request_options(FileDialogKind::Save, true, &options, "t2");
        assert_eq!(save.get("current_name"), Some(&Value::from("export.csv")));
        assert!(!save.contains_key("multiple"));
        let empty = FileDialogOptions {
            directory: Some(PathBuf::new()),
            file_name: Some(String::new()),
            ..Default::default()
        }
        .filter("Empty", &[]);
        let empty_save = request_options(FileDialogKind::Save, false, &empty, "t3");
        assert!(!empty_save.contains_key("filters"));
        assert!(!empty_save.contains_key("current_folder"));
        assert!(!empty_save.contains_key("current_name"));
        assert!(!empty_save.contains_key("accept_label"));

        let labeled = FileDialogOptions::new()
            .confirm_label("Öffnen")
            .name_field_label("Dateiname:")
            .message("Ignored on portal");
        for (kind, multiple) in [
            (FileDialogKind::Open, false),
            (FileDialogKind::Open, true),
            (FileDialogKind::Folder, false),
            (FileDialogKind::Folder, true),
            (FileDialogKind::Save, false),
        ] {
            let map = request_options(kind, multiple, &labeled, "t7");
            assert_eq!(map.get("accept_label"), Some(&Value::from("Öffnen")));
            assert!(!map.contains_key("name_field_label"));
            assert!(!map.contains_key("message"));
        }

        for ignored in ["", "   \t", "bad\0label"] {
            let blank = FileDialogOptions::new().confirm_label(ignored);
            assert!(!request_options(FileDialogKind::Open, false, &blank, "t8").contains_key("accept_label"));
            assert!(!request_options(FileDialogKind::Save, false, &blank, "t9").contains_key("accept_label"));
        }
        let with_checkboxes = FileDialogOptions::new()
            .checkbox("readonly", "Open read-only", false)
            .checkbox("hidden", "Include hidden", true);
        let expected_choices = encode_choices(vec![
            ("readonly".to_string(), "Open read-only".to_string(), Vec::new(), "false".to_string()),
            ("hidden".to_string(), "Include hidden".to_string(), Vec::new(), "true".to_string()),
        ]);
        for (kind, multiple) in [
            (FileDialogKind::Open, false),
            (FileDialogKind::Open, true),
            (FileDialogKind::Folder, false),
            (FileDialogKind::Save, false),
        ] {
            let map = request_options(kind, multiple, &with_checkboxes, "t10");
            assert_eq!(map.get("choices"), Some(&expected_choices));
        }
        assert!(!request_options(FileDialogKind::Open, false, &FileDialogOptions::default(), "t11").contains_key("choices"));

        let choice_reply = vec![
            ("readonly".to_string(), "true".to_string()),
            ("hidden".to_string(), "false".to_string()),
        ];
        let encoded_reply = Value::Array(
            Signature::from_static("(ss)"),
            choice_reply
                .iter()
                .map(|(k, v)| Value::Struct(vec![Value::Str(k.clone()), Value::Str(v.clone())]))
                .collect(),
        );
        let results_with_choices = VarDict::from([("choices".to_string(), encoded_reply)]);
        assert_eq!(reply_choices(&results_with_choices), choice_reply);
        assert_eq!(
            checked_from_choices(&with_checkboxes, &reply_choices(&results_with_choices)),
            vec!["readonly".to_string()]
        );
        assert!(reply_choices(&VarDict::new()).is_empty());
        let bad_choices = VarDict::from([("choices".to_string(), Value::from(42u32))]);
        assert!(reply_choices(&bad_choices).is_empty());
    }

    #[test]
    fn missing_portal_is_a_clear_error() {
        let method_err = |name: &str| Error::MethodError {
            name: name.to_owned(),
            message: Some("portal".to_owned()),
        };
        assert_eq!(dbus_error(method_err("org.freedesktop.DBus.Error.ServiceUnknown")), unavailable());
        assert_eq!(dbus_error(method_err("org.freedesktop.DBus.Error.UnknownMethod")), unavailable());
        assert_eq!(dbus_error(method_err("org.freedesktop.DBus.Error.Spawn.ChildExited")), unavailable());
        assert_ne!(dbus_error(method_err("org.freedesktop.DBus.Error.Failed")), unavailable());
    }

    #[test]
    fn standalone_parent_window_is_always_empty() {
        assert_eq!(standalone_parent_window(), "");
        assert_eq!(parent_window(0, None), "");
        assert_ne!(parent_window(0x1234, None), "");
        assert_ne!(parent_window(0, Some("wayland:handle")), "");
    }
}