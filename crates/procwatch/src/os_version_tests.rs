use super::{
    format_windows_version, from_android_release, from_apple_product_version, from_uname,
    os_version, parse_dotted_version, parse_os_release, parse_simulator_runtime_version,
};

#[test]
fn parse_dotted_version_handles_common_and_edge_cases() {
    assert_eq!(parse_dotted_version("26.2"), (Some(26), Some(2), None));
    assert_eq!(parse_dotted_version("15.4.1"), (Some(15), Some(4), Some(1)));
    assert_eq!(parse_dotted_version("27.0.1"), (Some(27), Some(0), Some(1)));
    assert_eq!(parse_dotted_version("24.04"), (Some(24), Some(4), None));
    assert_eq!(parse_dotted_version("41"), (Some(41), None, None));
    assert_eq!(parse_dotted_version(" 14.7.1\n"), (Some(14), Some(7), Some(1)));
    assert_eq!(parse_dotted_version("6.8.0-45-generic"), (Some(6), Some(8), Some(0)));
    assert_eq!(parse_dotted_version("6.8-rc1.2"), (Some(6), Some(8), None));
    assert_eq!(parse_dotted_version("15.4.1.99"), (Some(15), Some(4), Some(1)));
    assert_eq!(parse_dotted_version(""), (None, None, None));
    assert_eq!(parse_dotted_version("   "), (None, None, None));
    assert_eq!(parse_dotted_version("rolling"), (None, None, None));
    assert_eq!(parse_dotted_version("15.bad.1"), (Some(15), None, None));
    assert_eq!(parse_dotted_version("99999999999999999999.1"), (None, None, None));
}

#[test]
fn apple_product_version_formats_macos_and_ios() {
    let mac = from_apple_product_version("macOS", "26.2").unwrap();
    assert_eq!(mac.name(), "macOS");
    assert_eq!(mac.version(), "26.2");
    assert_eq!(mac.major(), Some(26));
    assert_eq!(mac.minor(), Some(2));
    assert_eq!(mac.patch(), None);
    assert_eq!(mac.build(), None);
    assert_eq!(mac.to_string(), "macOS 26.2");

    let mac_patch = from_apple_product_version("macOS", "15.4.1\n").unwrap();
    assert_eq!(mac_patch.version(), "15.4.1");
    assert_eq!(mac_patch.major(), Some(15));
    assert_eq!(mac_patch.minor(), Some(4));
    assert_eq!(mac_patch.patch(), Some(1));
    assert_eq!(mac_patch.to_string(), "macOS 15.4.1");

    let ios = from_apple_product_version("iOS", "27.0.1").unwrap();
    assert_eq!(ios.name(), "iOS");
    assert_eq!(ios.major(), Some(27));
    assert_eq!(ios.minor(), Some(0));
    assert_eq!(ios.patch(), Some(1));
    assert_eq!(ios.to_string(), "iOS 27.0.1");

    assert_eq!(from_apple_product_version("macOS", "  "), None);
}

#[test]
fn simulator_runtime_version_parses_valid_and_rejects_missing_or_invalid() {
    let ios18 = parse_simulator_runtime_version("iOS", Some("18.2")).unwrap();
    assert_eq!(ios18.name(), "iOS");
    assert_eq!(ios18.version(), "18.2");
    assert_eq!(ios18.major(), Some(18));
    assert_eq!(ios18.minor(), Some(2));
    assert_eq!(ios18.patch(), None);
    assert_eq!(ios18.build(), None);
    assert_eq!(ios18.to_string(), "iOS 18.2");

    let ios18_patch = parse_simulator_runtime_version("iOS", Some("18.2.1")).unwrap();
    assert_eq!(ios18_patch.version(), "18.2.1");
    assert_eq!(ios18_patch.major(), Some(18));
    assert_eq!(ios18_patch.minor(), Some(2));
    assert_eq!(ios18_patch.patch(), Some(1));
    assert_eq!(ios18_patch.to_string(), "iOS 18.2.1");

    let trimmed = parse_simulator_runtime_version("iOS", Some("  17.5  ")).unwrap();
    assert_eq!(trimmed.version(), "17.5");
    assert_eq!(trimmed.major(), Some(17));
    assert_eq!(trimmed.minor(), Some(5));
    assert_eq!(trimmed.patch(), None);
    assert_eq!(trimmed.to_string(), "iOS 17.5");

    let major_only = parse_simulator_runtime_version("visionOS", Some("26\n")).unwrap();
    assert_eq!(major_only.name(), "visionOS");
    assert_eq!(major_only.version(), "26");
    assert_eq!(major_only.major(), Some(26));
    assert_eq!(major_only.minor(), None);
    assert_eq!(major_only.patch(), None);
    assert_eq!(major_only.to_string(), "visionOS 26");

    assert_eq!(parse_simulator_runtime_version("iOS", None), None);
    for invalid in [
        "",
        "   ",
        "not-a-version",
        "v18.2",
        "18.bad",
        "18.",
        ".2",
        "18..2",
        "+18.2",
        "-1.0",
        "18.2-beta",
        "99999999999999999999.1",
    ] {
        assert_eq!(parse_simulator_runtime_version("iOS", Some(invalid)), None, "input={invalid:?}");
    }
}

#[test]
fn windows_version_formats_major_minor_build() {
    let win11 = format_windows_version(10, 0, 26100);
    assert_eq!(win11.name(), "Windows");
    assert_eq!(win11.version(), "10.0.26100");
    assert_eq!(win11.major(), Some(10));
    assert_eq!(win11.minor(), Some(0));
    assert_eq!(win11.patch(), None);
    assert_eq!(win11.build(), Some(26100));
    assert_eq!(win11.to_string(), "Windows 10.0.26100");

    let win10 = format_windows_version(10, 0, 19045);
    assert_eq!(win10.build(), Some(19045));
    assert_eq!(win10.to_string(), "Windows 10.0.19045");
}

#[test]
fn os_release_parses_quoted_unquoted_and_escaped_fields() {
    let ubuntu = concat!(
        "# comment line\n",
        "\n",
        "PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n",
        "NAME=\"Ubuntu\"\n",
        "VERSION_ID=\"24.04\"\n",
        "VERSION=\"24.04.1 LTS (Noble Numbat)\"\n",
    );
    let os = parse_os_release(ubuntu).unwrap();
    assert_eq!(os.name(), "Ubuntu");
    assert_eq!(os.version(), "24.04");
    assert_eq!(os.major(), Some(24));
    assert_eq!(os.minor(), Some(4));
    assert_eq!(os.patch(), None);
    assert_eq!(os.build(), None);
    assert_eq!(os.to_string(), "Ubuntu 24.04");

    let fedora = "NAME=\"Fedora Linux\"\nVERSION_ID=41\nPRETTY_NAME=\"Fedora Linux 41 (Workstation)\"\n";
    let os = parse_os_release(fedora).unwrap();
    assert_eq!(os.name(), "Fedora Linux");
    assert_eq!(os.version(), "41");
    assert_eq!(os.major(), Some(41));
    assert_eq!(os.minor(), None);
    assert_eq!(os.to_string(), "Fedora Linux 41");

    let alpine = "NAME='Alpine Linux'\r\nVERSION_ID=3.20.3\r\n";
    let os = parse_os_release(alpine).unwrap();
    assert_eq!(os.name(), "Alpine Linux");
    assert_eq!(os.version(), "3.20.3");
    assert_eq!(os.major(), Some(3));
    assert_eq!(os.minor(), Some(20));
    assert_eq!(os.patch(), Some(3));
    assert_eq!(os.to_string(), "Alpine Linux 3.20.3");

    // Double-quoted: unescapes only \", \\, \$, and \`, keeping other \x intact.
    let double_quoted = "NAME=\"Foo \\\"Bar\\\" \\$1 \\`ok\\` \\\\ \\n\"\nVERSION_ID=\"1.0\"\n";
    let os = parse_os_release(double_quoted).unwrap();
    assert_eq!(os.name(), "Foo \"Bar\" $1 `ok` \\ \\n");
    assert_eq!(os.to_string(), "Foo \"Bar\" $1 `ok` \\ \\n 1.0");

    // Single-quoted: literal, no backslash unescaping.
    let single_quoted = "NAME='Literal \\\" \\$ \\\\ \\n'\nVERSION_ID='2.0'\n";
    let os = parse_os_release(single_quoted).unwrap();
    assert_eq!(os.name(), "Literal \\\" \\$ \\\\ \\n");
    assert_eq!(os.version(), "2.0");

    // Unquoted: unescapes backslash-escaped characters (spaces, punctuation, backslashes).
    let unquoted = "NAME=Custom\\ Linux\\ \\(Dev\\)\\ \\\\x\nVERSION_ID=9\\.1\n";
    let os = parse_os_release(unquoted).unwrap();
    assert_eq!(os.name(), "Custom Linux (Dev) \\x");
    assert_eq!(os.version(), "9.1");
    assert_eq!(os.major(), Some(9));
    assert_eq!(os.minor(), Some(1));
}

#[test]
fn os_release_handles_rolling_and_missing_fields() {
    let arch = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nBUILD_ID=rolling\n";
    let os = parse_os_release(arch).unwrap();
    assert_eq!(os.name(), "Arch Linux");
    assert_eq!(os.version(), "");
    assert_eq!(os.major(), None);
    assert_eq!(os.to_string(), "Arch Linux");

    let sid = "NAME=\"Debian GNU/Linux\"\nPRETTY_NAME=\"Debian GNU/Linux trixie/sid\"\n";
    let os = parse_os_release(sid).unwrap();
    assert_eq!(os.to_string(), "Debian GNU/Linux trixie/sid");

    // PRETTY_NAME + VERSION_ID without NAME avoids duplicating the version in Display.
    let pretty_with_ver = "PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nVERSION_ID=\"24.04\"\n";
    let os = parse_os_release(pretty_with_ver).unwrap();
    assert_eq!(os.major(), Some(24));
    assert_eq!(os.minor(), Some(4));
    assert_eq!(os.to_string(), "Ubuntu 24.04.1 LTS");

    // PRETTY_NAME without embedded version still appends VERSION_ID in Display.
    let pretty_plain = "PRETTY_NAME=\"CustomOS\"\nVERSION_ID=\"2.1\"\n";
    let os = parse_os_release(pretty_plain).unwrap();
    assert_eq!(os.to_string(), "CustomOS 2.1");

    // Digit at end of OS name does not suppress a matching version token.
    let os2 = "NAME=\"OS2\"\nVERSION_ID=\"2\"\n";
    let os = parse_os_release(os2).unwrap();
    assert_eq!(os.to_string(), "OS2 2");

    // VERSION_ID alone defaults OS name to Linux.
    let version_only = "VERSION_ID=\"24.04\"\n";
    let os = parse_os_release(version_only).unwrap();
    assert_eq!(os.name(), "Linux");
    assert_eq!(os.version(), "24.04");
    assert_eq!(os.to_string(), "Linux 24.04");

    // Empty / comment-only / blank-quoted files return None so caller falls back to uname.
    assert_eq!(parse_os_release(""), None);
    assert_eq!(parse_os_release("# only comments\n\n"), None);
    assert_eq!(parse_os_release("NAME=\"\"\nVERSION_ID=\"\"\nPRETTY_NAME=\"\"\n"), None);
}

#[test]
fn android_and_uname_fallbacks_parse_cleanly() {
    let android15 = from_android_release("15").unwrap();
    assert_eq!(android15.name(), "Android");
    assert_eq!(android15.version(), "15");
    assert_eq!(android15.major(), Some(15));
    assert_eq!(android15.minor(), None);
    assert_eq!(android15.to_string(), "Android 15");

    let android8 = from_android_release("8.1.0").unwrap();
    assert_eq!(android8.major(), Some(8));
    assert_eq!(android8.minor(), Some(1));
    assert_eq!(android8.patch(), Some(0));
    assert_eq!(android8.to_string(), "Android 8.1.0");
    assert_eq!(from_android_release(" "), None);

    let linux_uname = from_uname("Linux", "6.8.0-45-generic").unwrap();
    assert_eq!(linux_uname.name(), "Linux");
    assert_eq!(linux_uname.version(), "6.8.0-45-generic");
    assert_eq!(linux_uname.major(), Some(6));
    assert_eq!(linux_uname.minor(), Some(8));
    assert_eq!(linux_uname.patch(), Some(0));
    assert_eq!(linux_uname.to_string(), "Linux 6.8.0-45-generic");

    let android_uname = from_uname("Android", "6.1.75-android14-11").unwrap();
    assert_eq!(android_uname.to_string(), "Android 6.1.75-android14-11");
    assert_eq!(from_uname("", ""), None);
}

#[cfg(any(target_vendor = "apple", windows, all(unix, not(target_arch = "wasm32"))))]
#[test]
fn os_version_smoke_and_cached_zero_alloc() {
    #[cfg(all(target_vendor = "apple", target_abi = "sim"))]
    {
        // `procwatch` has no Rune dependencies, so read the environment variable directly.
        #[allow(clippy::disallowed_methods)]
        let raw = std::env::var("SIMULATOR_RUNTIME_VERSION").ok();
        if parse_simulator_runtime_version(super::apple_os_name(), raw.as_deref()).is_none() {
            let first = os_version();
            assert!(first.is_none(), "SIMULATOR_RUNTIME_VERSION={raw:?}, got {first:?}");
            let allocs_before = crate::alloc::thread_allocations();
            let second = os_version();
            assert_eq!(crate::alloc::thread_allocations(), allocs_before);
            assert!(second.is_none());
            return;
        }
    }

    let first = os_version().expect("os_version should succeed on host target");
    assert!(!first.name().is_empty(), "{first:?}");
    assert!(!first.to_string().is_empty(), "{first:?}");

    #[cfg(target_os = "macos")]
    {
        assert_eq!(first.name(), "macOS");
        assert!(first.major().is_some_and(|m| m >= 10), "{first:?}");
    }
    #[cfg(target_os = "ios")]
    {
        assert_eq!(first.name(), "iOS");
        assert!(first.major().is_some_and(|m| m >= 12), "{first:?}");
    }
    #[cfg(windows)]
    {
        assert_eq!(first.name(), "Windows");
        assert!(first.major().is_some_and(|m| m >= 6), "{first:?}");
        assert!(first.build().is_some_and(|b| b > 0), "{first:?}");
        assert_eq!(first.patch(), None);
    }
    #[cfg(target_os = "android")]
    {
        assert_eq!(first.name(), "Android");
    }

    let allocs_before = crate::alloc::thread_allocations();
    let second = os_version().expect("cached os_version should remain Some");
    assert_eq!(crate::alloc::thread_allocations(), allocs_before);
    assert!(std::ptr::eq(first, second));
}

#[cfg(not(any(target_vendor = "apple", windows, all(unix, not(target_arch = "wasm32")))))]
#[test]
fn os_version_is_none_on_unsupported_targets() {
    assert_eq!(os_version(), None);
}
