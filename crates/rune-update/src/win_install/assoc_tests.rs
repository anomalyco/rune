//! Unit tests for `win_install::assoc::command_points_inside` path normalization.

#![forbid(unsafe_code)]

use std::path::Path;

use super::command_points_inside;

#[test]
fn command_points_inside_normalizes_separators_verbatim_and_dot_segments() {
    let root = Path::new(r"C:\Apps\MyApp");

    assert!(command_points_inside(r#""C:\Apps\MyApp\app.exe" "%1""#, root));
    assert!(command_points_inside(r#""c:/apps/myapp/bin/app.exe" "%1""#, root));
    assert!(command_points_inside(r#""\\?\C:\Apps\MyApp\app.exe" "%1""#, root));
    assert!(command_points_inside(
        r#""C:\Apps\MyApp\sub\..\app.exe" "%1""#,
        root
    ));
    assert!(command_points_inside(
        r#""C:\Apps\MyApp\.\app.exe" "%1""#,
        root
    ));
    assert!(command_points_inside(
        r"C:\Apps\MyApp\app.exe --open",
        Path::new(r"\\?\C:\Apps\MyApp\")
    ));

    // Parent-directory escapes, sibling prefixes, and the root directory itself are rejected.
    assert!(!command_points_inside(
        r#""C:\Apps\MyApp\..\OtherApp\other.exe" "%1""#,
        root
    ));
    assert!(!command_points_inside(
        r#""C:/Apps/MyApp/../OtherApp/other.exe" "%1""#,
        root
    ));
    assert!(!command_points_inside(
        r#""C:\Apps\MyApp\..\..\..\Windows\cmd.exe""#,
        root
    ));
    assert!(!command_points_inside(r#""C:\Apps\MyApp2\app.exe""#, root));
    assert!(!command_points_inside(r#""C:\Apps\MyApp""#, root));
    assert!(!command_points_inside(r#""C:\Apps\MyApp\""#, root));
    assert!(!command_points_inside(r#""D:\Apps\MyApp\app.exe""#, root));
    assert!(!command_points_inside(r#""C:Apps\MyApp\app.exe""#, root));
    assert!(!command_points_inside(r#""C:\Apps\MyApp\app.exe"#, root));
    assert!(!command_points_inside("", root));
    assert!(!command_points_inside(
        r#""C:\Apps\MyApp\app.exe""#,
        Path::new("")
    ));
}

#[test]
fn command_points_inside_handles_unc_and_verbatim_unc_paths() {
    let root = Path::new(r"\\files.example\share\MyApp");
    assert!(command_points_inside(
        r#""\\?\UNC\files.example\share\MyApp\app.exe" "%1""#,
        root
    ));
    assert!(!command_points_inside(
        r#""\\files.example\share\MyApp\..\Other\app.exe""#,
        root
    ));
    assert!(!command_points_inside(
        r#""\\files.example\share\MyApp\..\..\other\app.exe""#,
        root
    ));
    assert!(!command_points_inside(
        r#""\\.\C:\Apps\MyApp\app.exe""#,
        Path::new(r"C:\Apps\MyApp")
    ));
}
