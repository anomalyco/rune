use std::sync::{Arc, Mutex};
use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
use super::Input;

#[test]
fn decode_caught_panic_emits_image_decode_panic_diagnostic() {
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            rune_core::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    let result = Input::Panic.decode_caught(&|| true);
    assert!(matches!(result, Some(Err(_))));

    let list = rune_core::sync::lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Image);
    assert_eq!(list[0].severity(), DiagnosticSeverity::Error);
    assert_eq!(list[0].code(), DiagnosticCode::ImageDecodePanic);
    assert_eq!(list[0].window(), None);
    assert!(list[0].message().contains("decoder bug"));
}
