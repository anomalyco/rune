use super::widget::{
    MAX_PROVIDER_CLASS_LEN, notify_widget_view_data_changed, request_widget_update,
    resolve_provider_fqcn, validate_provider_class,
};

#[test]
fn validate_provider_class_accepts_relative_fqcn_and_inner_classes() {
    for valid in [
        ".InboxWidgetProvider",
        ".widget.InboxWidgetProvider",
        "dev.rune.hello.InboxWidgetProvider",
        "dev.rune.hello.Widgets$InboxProvider",
        "._Widget1$Inner",
        "InboxWidgetProvider",
    ] {
        assert_eq!(
            validate_provider_class(valid),
            Some(valid),
            "expected valid provider class: {valid:?}"
        );
    }

    let max_len = format!(".{}", "A".repeat(MAX_PROVIDER_CLASS_LEN - 1));
    assert_eq!(max_len.len(), MAX_PROVIDER_CLASS_LEN);
    assert_eq!(validate_provider_class(&max_len), Some(max_len.as_str()));

    let too_long = format!(".{}", "A".repeat(MAX_PROVIDER_CLASS_LEN));
    assert_eq!(validate_provider_class(&too_long), None);
}

#[test]
fn validate_provider_class_rejects_malformed_inputs() {
    for invalid in [
        "",
        " ",
        "\t",
        "\n",
        " .InboxWidgetProvider",
        ".InboxWidgetProvider ",
        "dev.rune.Inbox Widget",
        "dev.rune.Inbox\0Provider",
        ".Inbox\0",
        "dev/rune/InboxWidgetProvider",
        "/InboxWidgetProvider",
        ".",
        "..",
        "..Foo",
        ".Foo.",
        "dev.rune..Foo",
        "dev.rune.Foo.",
        "123Invalid",
        ".123Invalid",
        "dev.123.InboxWidgetProvider",
        "dev.rune.Inbox-Provider",
        "dev.rune.Inbox:Provider",
        "dev.rune.Inbox;Provider",
    ] {
        assert_eq!(
            validate_provider_class(invalid),
            None,
            "expected invalid provider class to be rejected: {invalid:?}"
        );
    }
}

#[test]
fn resolve_provider_fqcn_expands_relative_and_preserves_fqcn() {
    assert_eq!(
        resolve_provider_fqcn("dev.rune.hello", ".InboxWidgetProvider"),
        Some("dev.rune.hello.InboxWidgetProvider".to_owned())
    );
    assert_eq!(
        resolve_provider_fqcn("dev.rune.hello", ".widget.InboxWidgetProvider"),
        Some("dev.rune.hello.widget.InboxWidgetProvider".to_owned())
    );
    assert_eq!(
        resolve_provider_fqcn("dev.rune.hello", "dev.rune.hello.InboxWidgetProvider"),
        Some("dev.rune.hello.InboxWidgetProvider".to_owned())
    );
    assert_eq!(
        resolve_provider_fqcn("dev.rune.hello", "com.other.Widgets$InboxProvider"),
        Some("com.other.Widgets$InboxProvider".to_owned())
    );

    for bad_pkg in [
        "",
        "single",
        ".dev.rune",
        "dev.rune.",
        "dev..rune",
        "dev.123.rune",
        "dev.rune/app",
        "dev.rune\0app",
        "dev.rune$app",
        "dev.rune app",
    ] {
        assert_eq!(
            resolve_provider_fqcn(bad_pkg, ".InboxWidgetProvider"),
            None,
            "expected invalid package to be rejected: {bad_pkg:?}"
        );
    }

    for bad_provider in ["", ".", "..Foo", "dev.rune..Foo", "123Invalid", "dev/rune/Foo"] {
        assert_eq!(
            resolve_provider_fqcn("dev.rune.hello", bad_provider),
            None,
            "expected invalid provider to be rejected: {bad_provider:?}"
        );
    }
}

#[test]
fn bridge_entry_points_fail_closed_when_uninitialized_or_invalid() {
    assert!(!request_widget_update(""));
    assert!(!request_widget_update("..Foo"));
    assert!(!request_widget_update("123Invalid"));
    assert!(!request_widget_update(".InboxWidgetProvider"));

    assert!(!notify_widget_view_data_changed(".InboxWidgetProvider", 0));
    assert!(!notify_widget_view_data_changed("", 42));
    assert!(!notify_widget_view_data_changed("dev.rune..Foo", 42));
    assert!(!notify_widget_view_data_changed(".InboxWidgetProvider", 42));
}

#[cfg(target_os = "android")]
#[test]
fn public_rune_android_widget_exports_fail_closed_pre_init() {
    assert!(!crate::android::request_widget_update(""));
    assert!(!crate::android::request_widget_update(".InboxWidgetProvider"));
    assert!(!crate::android::notify_widget_view_data_changed(".InboxWidgetProvider", 0));
    assert!(!crate::android::notify_widget_view_data_changed(".InboxWidgetProvider", 42));
}
