//! xdg-desktop-portal FileChooser over zbus. Dialog tasks run on the shared portal worker
//! (`platform::portal::spawn`), so any executor can poll them, the event loop never blocks,
//! and no thread is leaked per call. Dropping the future closes the portal request.
use super::{DialogAnswer, DialogOutcome, FileDialogChoice, FileDialogChoiceResult, FileDialogError, FileDialogFilesResult, FileDialogKind, FileDialogOptions, FileDialogResult, SaveFileDialogResult, default_checked_ids};
use super::portal_format::{Filter, accept_label, checked_from_choices, choices, filters, filters_indexed, outcome, outcome_many, outcome_save, parent_window, path_bytes};
use crate::platform::portal::{self, DEST, PATH, RequestError, RequestTimeouts};
use futures_lite::FutureExt;
use std::{collections::HashMap, time::Duration};
use zbus::{Connection, Proxy, zvariant::{OwnedValue, Value}};

const INTERFACE: &str = "org.freedesktop.portal.FileChooser";
/// Connecting, D-Bus activation of the portal and the method call. The user's choice itself
/// has no timeout.
const RPC_TIMEOUT: Duration = Duration::from_secs(30);



#[cold]
#[inline(never)]
fn unavailable() -> FileDialogError { FileDialogError("no XDG desktop portal FileChooser is available".into()) }
#[cold]
#[inline(never)]
fn dbus_error(e: zbus::Error) -> FileDialogError {
    if portal::is_unavailable(&e) {
        return unavailable();
    }
    FileDialogError(e.to_string())
}

fn request_options<'a>(kind: FileDialogKind, multiple: bool, options: &'a FileDialogOptions, token: &'a str) -> HashMap<&'static str, Value<'a>> {
    let mut map = HashMap::from([("handle_token", Value::from(token)), ("modal", Value::from(true))]);
    let filters = filters(options);
    if !filters.is_empty() && kind != FileDialogKind::Folder { map.insert("filters", Value::from(filters)); }
    if let Some(bytes) = options.directory.as_deref().and_then(path_bytes) {
        map.insert("current_folder", Value::from(bytes));
    }
    if multiple && matches!(kind, FileDialogKind::Open | FileDialogKind::Folder) { map.insert("multiple", Value::from(true)); }
    if kind == FileDialogKind::Folder { map.insert("directory", Value::from(true)); }
    if kind == FileDialogKind::Save && let Some(name) = options.file_name.as_deref().filter(|s| !s.is_empty()) {
        map.insert("current_name", Value::from(name));
    }
    if let Some(label) = accept_label(options) {
        map.insert("accept_label", Value::from(label));
    }
    let dialog_choices = choices(options);
    if !dialog_choices.is_empty() {
        map.insert("choices", Value::from(dialog_choices));
    }
    map
}
/// A reply's `uris`, empty when absent or mistyped.
fn uris(results: &HashMap<String, OwnedValue>) -> Vec<String> {
    results.get("uris").and_then(|v| v.try_clone().ok()).and_then(|v| Vec::<String>::try_from(v).ok()).unwrap_or_default()
}

/// A reply's `current_filter` (`(sa(us))`), `None` when absent or mistyped.
fn current_filter(results: &HashMap<String, OwnedValue>) -> Option<Filter> {
    results.get("current_filter").and_then(|v| v.try_clone().ok()).and_then(|v| Filter::try_from(v).ok())
}

/// A reply's `choices` (`a(ss)`), empty when absent or mistyped.
fn reply_choices(results: &HashMap<String, OwnedValue>) -> Vec<(String, String)> {
    results
        .get("choices")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| Vec::<(String, String)>::try_from(v).ok())
        .unwrap_or_default()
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
    show_outcome(FileDialogKind::Save, false, options).await.map(DialogAnswer::into_save_choice)
}

pub(super) async fn show_choice(kind: FileDialogKind, multiple: bool, options: FileDialogOptions) -> FileDialogChoiceResult {
    let defaults = default_checked_ids(&options.checkboxes);
    let multiple = multiple && kind != FileDialogKind::Save;
    show_outcome(kind, multiple, options).await.map(|ans| ans.into_choice(multiple, &defaults))
}

async fn show_outcome_with_parent(
    kind: FileDialogKind,
    multiple: bool,
    options: FileDialogOptions,
    parent: String,
) -> DialogOutcome {
    let (reply, result) = async_channel::bounded(1);
    portal::spawn(move || run(kind, multiple, options, parent, reply)).map_err(FileDialogError)?;
    result.recv().await.unwrap_or_else(|_| Err(FileDialogError("file dialog worker stopped".into())))
}

pub(super) async fn show_outcome(kind: FileDialogKind, multiple: bool, options: FileDialogOptions) -> DialogOutcome {
    let wayland = crate::platform::wayland::foreign::wire::parent();
    let parent = parent_window(super::presenter::focused_x11_parent(), wayland.as_deref());
    show_outcome_with_parent(kind, multiple, options, parent).await
}

/// Presents a standalone portal FileChooser with an empty `parent_window` (`""`) so a floating
/// overlay never attaches the dialog to (or raises/unminimizes) a background main window.
pub(super) async fn show_standalone_outcome(kind: FileDialogKind, multiple: bool, options: FileDialogOptions) -> DialogOutcome {
    show_outcome_with_parent(kind, multiple, options, standalone_parent_window()).await
}

fn standalone_parent_window() -> String {
    String::new()
}

async fn run(kind: FileDialogKind, multiple: bool, options: FileDialogOptions, parent: String, reply: async_channel::Sender<DialogOutcome>) {
    let token = portal::next_token("file_dialog");
    let conn = match portal::timeout(RPC_TIMEOUT, async {
        reply.closed().await;
        Ok(None)
    }.or(async {
        // No session bus means this desktop cannot supply the portal.
        Connection::session().await.map(Some).map_err(|_| unavailable())
    })).await {
        Some(Ok(Some(conn))) => conn,
        Some(Ok(None)) => return,
        Some(Err(e)) => { reply.try_send(Err(e)).ok(); return; }
        None => { reply.try_send(Err(FileDialogError("file dialog portal timed out".into()))).ok(); return; }
    };
    let portal_proxy = match portal::timeout(RPC_TIMEOUT, async {
        reply.closed().await;
        Ok(None)
    }.or(async {
        portal::register_app_id(&conn).await;
        Proxy::new(&conn, DEST, PATH, INTERFACE).await.map(Some).map_err(dbus_error)
    })).await {
        Some(Ok(Some(proxy))) => proxy,
        Some(Ok(None)) => { conn.close().await.ok(); return; }
        Some(Err(e)) => { conn.close().await.ok(); reply.try_send(Err(e)).ok(); return; }
        None => { conn.close().await.ok(); reply.try_send(Err(FileDialogError("file dialog portal timed out".into()))).ok(); return; }
    };
    // A folder is OpenFile's `directory` choice (portal version 3).
    let method = match kind { FileDialogKind::Open | FileDialogKind::Folder => "OpenFile", FileDialogKind::Save => "SaveFile" };
    let sent_filters = if kind == FileDialogKind::Save { filters_indexed(&options) } else { Vec::new() };
    let body = (parent.as_str(), options.title.as_str(), request_options(kind, multiple, &options, &token));
    let response = portal::request(
        &conn,
        &portal_proxy,
        &token,
        method,
        &body,
        RequestTimeouts { rpc: RPC_TIMEOUT, response: None },
        reply.closed(),
    ).await;
    conn.close().await.ok();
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
            reply.try_send(answer).ok();
        }
        Err(RequestError::Cancelled) => {}
        Err(RequestError::Dbus(e)) => { reply.try_send(Err(dbus_error(e))).ok(); }
        Err(RequestError::Unavailable) => { reply.try_send(Err(unavailable())).ok(); }
        Err(RequestError::TimedOut) => { reply.try_send(Err(FileDialogError("file dialog portal timed out".into()))).ok(); }
        Err(RequestError::Disconnected) => { reply.try_send(Err(FileDialogError("file dialog portal disconnected".into()))).ok(); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use zbus::fdo;
    #[test]
    fn reply_uris_are_read_from_the_results_map() {
        let list = vec!["file:///tmp/a%20b".to_string(), "file:///tmp/c".to_string()];
        let results = HashMap::from([("uris".to_string(), OwnedValue::try_from(Value::from(list.clone())).unwrap())]);
        assert_eq!(uris(&results), list);
        assert_eq!(outcome(0, &uris(&results)).unwrap(), Some(PathBuf::from("/tmp/a b")));
        assert_eq!(
            outcome_many(0, &uris(&results)).unwrap(),
            Some(vec![PathBuf::from("/tmp/a b"), PathBuf::from("/tmp/c")])
        );
        assert!(uris(&HashMap::new()).is_empty());
        let mistyped = HashMap::from([("uris".to_string(), OwnedValue::try_from(Value::from(7u32)).unwrap())]);
        assert!(uris(&mistyped).is_empty());

        let filter: Filter = ("DXF".to_string(), vec![(0u32, "*.[dD][xX][fF]".to_string())]);
        let with_filter = HashMap::from([
            ("uris".to_string(), OwnedValue::try_from(Value::from(vec!["file:///tmp/out".to_string()])).unwrap()),
            ("current_filter".to_string(), OwnedValue::try_from(Value::from(filter.clone())).unwrap()),
        ]);
        assert_eq!(current_filter(&with_filter), Some(filter));
        assert_eq!(current_filter(&HashMap::new()), None);
        let bad_filter = HashMap::from([("current_filter".to_string(), OwnedValue::try_from(Value::from("DXF")).unwrap())]);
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
        let options = FileDialogOptions { title: "Import".into(), directory: Some("/home/a/Downloads".into()),
            file_name: Some("export.csv".into()), ..Default::default() }.filter("Exports", &["csv"]);
        let open = request_options(FileDialogKind::Open, false, &options, "t1");
        assert_eq!(open.get("handle_token"), Some(&Value::from("t1")));
        assert_eq!(open.get("filters"), Some(&Value::from(vec![("Exports".to_string(), vec![(0u32, "*.[cC][sS][vV]".to_string())])])));
        assert_eq!(open.get("current_folder"), Some(&Value::from(b"/home/a/Downloads\0".to_vec())));
        assert!(!open.contains_key("current_name"));
        assert!(!open.contains_key("directory"));
        assert!(!open.contains_key("multiple"));
        let open_many = request_options(FileDialogKind::Open, true, &options, "t5");
        assert_eq!(open_many.get("multiple"), Some(&Value::from(true)));
        assert_eq!(open_many.get("filters"), Some(&Value::from(vec![("Exports".to_string(), vec![(0u32, "*.[cC][sS][vV]".to_string())])])));
        assert_eq!(open_many.get("current_folder"), Some(&Value::from(b"/home/a/Downloads\0".to_vec())));
        assert!(!open_many.contains_key("current_name"));
        assert!(!open_many.contains_key("directory"));
        let allow_dirs = options.clone().allow_directories(true);
        let open_allow_dirs = request_options(FileDialogKind::Open, true, &allow_dirs, "t6");
        assert!(!open_allow_dirs.contains_key("directory"));
        let folder = request_options(FileDialogKind::Folder, false, &options, "t4");
        assert_eq!(folder.get("directory"), Some(&Value::from(true)));
        assert!(!folder.contains_key("filters"));
        assert!(!folder.contains_key("multiple"));
        assert_eq!(folder.get("current_folder"), Some(&Value::from(b"/home/a/Downloads\0".to_vec())));
        let folder_many = request_options(FileDialogKind::Folder, true, &options, "t4m");
        assert_eq!(folder_many.get("directory"), Some(&Value::from(true)));
        assert_eq!(folder_many.get("multiple"), Some(&Value::from(true)));
        assert!(!folder_many.contains_key("filters"));
        assert!(!folder_many.contains_key("current_name"));
        assert_eq!(folder_many.get("current_folder"), Some(&Value::from(b"/home/a/Downloads\0".to_vec())));
        let save = request_options(FileDialogKind::Save, true, &options, "t2");
        assert_eq!(save.get("current_name"), Some(&Value::from("export.csv")));
        assert!(!save.contains_key("multiple"));
        let empty = FileDialogOptions { directory: Some(PathBuf::new()), file_name: Some(String::new()), ..Default::default() }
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
        let expected_choices = vec![
            ("readonly".to_string(), "Open read-only".to_string(), Vec::<(String, String)>::new(), "false".to_string()),
            ("hidden".to_string(), "Include hidden".to_string(), Vec::<(String, String)>::new(), "true".to_string()),
        ];
        for (kind, multiple) in [
            (FileDialogKind::Open, false),
            (FileDialogKind::Open, true),
            (FileDialogKind::Folder, false),
            (FileDialogKind::Save, false),
        ] {
            let map = request_options(kind, multiple, &with_checkboxes, "t10");
            assert_eq!(map.get("choices"), Some(&Value::from(expected_choices.clone())));
        }
        assert!(!request_options(FileDialogKind::Open, false, &FileDialogOptions::default(), "t11").contains_key("choices"));

        let choice_reply = vec![("readonly".to_string(), "true".to_string()), ("hidden".to_string(), "false".to_string())];
        let results_with_choices = HashMap::from([
            ("choices".to_string(), OwnedValue::try_from(Value::from(choice_reply.clone())).unwrap()),
        ]);
        assert_eq!(reply_choices(&results_with_choices), choice_reply);
        assert_eq!(checked_from_choices(&with_checkboxes, &reply_choices(&results_with_choices)), vec!["readonly".to_string()]);
        assert!(reply_choices(&HashMap::new()).is_empty());
        let bad_choices = HashMap::from([("choices".to_string(), OwnedValue::try_from(Value::from(42u32)).unwrap())]);
        assert!(reply_choices(&bad_choices).is_empty());
    }
    #[test]
    fn missing_portal_is_a_clear_error() {
        let fdo = |e| zbus::Error::FDO(Box::new(e));
        let method_err = |name: &str| {
            let call = zbus::Message::method_call("/", "OpenFile").unwrap().build(&()).unwrap();
            let reply = zbus::Message::error(&call.header(), name).unwrap().build(&"portal").unwrap();
            zbus::Error::from(reply)
        };
        assert_eq!(dbus_error(fdo(fdo::Error::ServiceUnknown("portal".into()))), unavailable());
        assert_eq!(dbus_error(fdo(fdo::Error::UnknownMethod("OpenFile".into()))), unavailable());
        assert_eq!(dbus_error(fdo(fdo::Error::SpawnChildExited("portal".into()))), unavailable());
        assert_ne!(dbus_error(fdo(fdo::Error::Failed("x".into()))), unavailable());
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
