//! Opt-in, token-only platform payment sheets (`Tx::pay`).
//!
//! Enable `rune`'s `pay` Cargo feature (off by default) to activate native payment sheets:
//!
//! - **iOS (Apple Pay):** links `PassKit.framework` and presents
//!   `PKPaymentAuthorizationController`. Your app bundle must include the Apple Pay capability
//!   (`com.apple.developer.in-app-payments`) for your merchant identifier.
//! - **Android (Google Pay):** invokes `com.google.android.gms:play-services-wallet` reflectively
//!   via `RunePayment` when your host app bundles it (and declares
//!   `com.google.android.gms.wallet.api.enabled` in `AndroidManifest.xml`), or delegates to a
//!   custom `RuneView.onPayment` callback. Rune never bundles proprietary Play Services AARs.
//!
//! Rune never reads or stores card numbers. Only the opaque payment token is returned in
//! [`PaymentResult::Paid`] for your server to submit to your payment gateway.

pub use rune_el::pay::*;

#[cfg(any(target_os = "ios", target_os = "android", test))]
pub(crate) mod plan;

#[cfg(test)]
mod tests;

/// Returns whether the platform payment sheet backend is available in this build and on this
/// device.
///
/// - **iOS (with `pay`):** calls `PKPaymentAuthorizationController.canMakePayments()`.
/// - **Android (with `pay`):** returns `true` when `com.google.android.gms.wallet.Wallet` is
///   present on the app's classpath. Google Pay's asynchronous `PaymentsClient.isReadyToPay` check
///   runs when [`Tx::pay`](crate::Tx::pay) presents the sheet.
/// - **Other platforms or without `pay`:** returns `false`.
pub fn available() -> bool {
    #[cfg(all(target_os = "ios", feature = "pay"))]
    {
        return crate::platform::ios::pay::available();
    }
    #[cfg(all(target_os = "android", feature = "pay"))]
    {
        return crate::platform::android::pay_jni::available();
    }
    #[allow(unreachable_code)]
    false
}

/// Returns whether the user can make payments using at least one of `networks`.
///
/// - **iOS (with `pay`):** calls `PKPaymentAuthorizationController.canMakePaymentsUsingNetworks:`.
///   Returns `false` when `networks` is empty.
/// - **Android (with `pay`):** returns `false` when `networks` is empty, otherwise mirrors
///   [`available`] (network-level readiness is verified asynchronously via
///   `PaymentsClient.isReadyToPay` when [`Tx::pay`](crate::Tx::pay) runs).
/// - **Other platforms or without `pay`:** returns `false`.
pub fn available_for(networks: &[PaymentNetwork]) -> bool {
    if networks.is_empty() {
        return false;
    }
    #[cfg(all(target_os = "ios", feature = "pay"))]
    {
        return crate::platform::ios::pay::available_for(networks);
    }
    #[cfg(all(target_os = "android", feature = "pay"))]
    {
        return crate::platform::android::pay_jni::available();
    }
    #[allow(unreachable_code)]
    false
}
