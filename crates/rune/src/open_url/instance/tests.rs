use super::{is_link, opens};

fn schemes(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_ascii_lowercase()).collect()
}

#[test]
fn a_link_has_a_scheme_and_a_path_or_a_flag_is_none() {
    assert!(is_link("myapp://open?id=1"));
    assert!(is_link("http://localhost:4096"));
    assert!(!is_link(r"C:\Users\me\notes.txt"));
    assert!(!is_link("C://work/app"), "a one-letter drive scheme is a path, not a link");
    assert!(!is_link("--server"));
    assert!(!is_link("--server=http://localhost:4096"));
    assert!(!is_link("://nothing"));
}

#[test]
fn every_link_opens_until_the_app_names_its_schemes() {
    assert!(opens("myapp://open?id=1", None));
    assert!(opens("http://localhost:4096", None));
    assert!(!opens("--server", None));
}

#[test]
fn a_flags_url_value_is_not_a_link_once_the_app_names_its_schemes() {
    let own = schemes(&["myapp"]);
    let launch = ["--server", "http://localhost:4096", "myapp://open?id=1", "--verbose"];
    let links: Vec<&str> = launch.iter().copied().filter(|a| opens(a, Some(&own))).collect();
    assert_eq!(links, ["myapp://open?id=1"]);
}

#[test]
fn a_launch_with_only_a_flags_url_has_no_links_so_it_reopens_the_app() {
    let own = schemes(&["myapp"]);
    assert!(!["--server", "http://localhost:4096"].iter().any(|a| opens(a, Some(&own))));
}

#[test]
fn the_apps_schemes_match_whole_and_without_case() {
    let own = schemes(&["MyApp", "myapp-dev"]);
    assert!(opens("myapp://a", Some(&own)));
    assert!(opens("MYAPP://a", Some(&own)));
    assert!(opens("myapp-dev://a", Some(&own)));
    assert!(!opens("myapp-beta://a", Some(&own)));
    assert!(!opens("my://a", Some(&own)));
    assert!(!opens("https://example.com/?next=myapp://a", Some(&own)));
}

#[test]
fn an_app_that_names_no_scheme_opens_no_link() {
    assert!(!opens("myapp://a", Some(&[])));
}

#[test]
fn single_instance_dbus_gating_respects_opt_out_claim_and_release() {
    use super::should_serve_dbus;
    assert!(should_serve_dbus(true, Some("dev.example.Files"), false));
    assert!(!should_serve_dbus(false, Some("dev.example.Files"), false), "single_instance_dbus(false) opts out");
    assert!(!should_serve_dbus(true, None, false), "unclaimed process does not serve D-Bus");
    assert!(!should_serve_dbus(true, Some("dev.example.Files"), true), "released instance does not serve D-Bus");

    let spec = crate::AppSpec::new("Files", (320.0, 240.0), || (), |_, _| crate::el());
    let default_app = crate::App::new(spec);
    assert!(default_app.single_instance_dbus, "D-Bus serving is on by default");
    let opted_out = default_app.single_instance_dbus(false);
    assert!(!opted_out.single_instance_dbus);
}

#[test]
fn macos_bundled_single_instance_is_opt_in() {
    use super::{SingleInstanceOptions, should_claim_macos_socket};
    let defaults = SingleInstanceOptions::new();
    assert_eq!(defaults, SingleInstanceOptions::default());
    assert!(should_claim_macos_socket(false, defaults), "unbundled macOS claims by default");
    assert!(!should_claim_macos_socket(true, defaults), "bundled macOS skips socket by default");
    let opted_in = SingleInstanceOptions::new().macos_bundled(true);
    assert!(should_claim_macos_socket(true, opted_in), "bundled macOS claims when opted in");
    assert!(should_claim_macos_socket(false, opted_in));
    assert!(!should_claim_macos_socket(true, opted_in.macos_bundled(false)));
}

#[test]
fn sort_with_skips_non_utf8_os_args_without_panicking() {
    use std::ffi::OsString;
    let mut args = vec![OsString::from("myapp://open?id=1"), OsString::from("--new-window")];
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        args.push(OsString::from_vec(b"/tmp/bad\xffname".to_vec()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        args.push(OsString::from_wide(&[0xD800, b'a' as u16]));
    }
    let (links, _files) = super::sort_with(&args, None);
    assert_eq!(links, ["myapp://open?id=1"]);
}
