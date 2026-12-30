//! Pure, platform-independent planning and wire decoding for Apple Pay and Google Pay.
//!
//! Compiles on every test target without `rune-json`, `PassKit`, or JNI so currency formatting,
//! Google Pay API v2.0 JSON serialization, credential validation, and status decoding are tested
//! off-device.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use crate::pay::{
    PaymentEnvironment, PaymentNetwork, PaymentRequest, PaymentResult, format_minor_units,
};

/// Wire status constants shared with `dev.rune.RuneView.nativePaymentResult`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const STATUS_PAID: i32 = 0;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const STATUS_CANCELLED: i32 = 1;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const STATUS_FAILED: i32 = 2;

/// `com.google.android.gms.wallet.WalletConstants.ENVIRONMENT_PRODUCTION`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const GOOGLE_ENV_PRODUCTION: i32 = 1;
/// `com.google.android.gms.wallet.WalletConstants.ENVIRONMENT_TEST`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const GOOGLE_ENV_TEST: i32 = 3;

/// Validated, decimal-formatted Apple Pay request ready for `PKPaymentRequest`.
#[cfg_attr(not(any(all(target_os = "ios", feature = "pay"), test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApplePayPlan {
    pub(crate) merchant_id: String,
    pub(crate) country_code: String,
    pub(crate) currency_code: String,
    pub(crate) networks: Vec<PaymentNetwork>,
    /// `(label, decimal_amount)` pairs; the last entry is always the grand total.
    pub(crate) summary_items: Vec<(String, String)>,
}

/// Validated Google Pay API v2.0 request ready for `dev.rune.RuneView.startPayment`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GooglePayPlan {
    pub(crate) id: u64,
    pub(crate) environment: i32,
    pub(crate) is_ready_json: String,
    pub(crate) payment_data_json: String,
}

/// Validates and formats a [`PaymentRequest`] for iOS `PKPaymentRequest`.
#[cfg_attr(not(any(all(target_os = "ios", feature = "pay"), test)), allow(dead_code))]
pub(crate) fn plan_apple_pay(request: &PaymentRequest) -> Result<ApplePayPlan, String> {
    request.validate()?;
    let merchant_id = request
        .apple_merchant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "apple_merchant_id is required for Apple Pay".to_owned())?
        .to_owned();
    let exp = request.effective_exponent();
    let total = request.effective_total()?;
    let mut summary_items = Vec::with_capacity(request.items.len() + 1);
    for item in &request.items {
        summary_items.push((
            item.label.trim().to_owned(),
            format_minor_units(item.amount_minor, exp),
        ));
    }
    summary_items.push((total.label, format_minor_units(total.amount_minor, exp)));
    Ok(ApplePayPlan {
        merchant_id,
        country_code: request.country_code.trim().to_ascii_uppercase(),
        currency_code: request.currency_code.trim().to_ascii_uppercase(),
        networks: request.networks.clone(),
        summary_items,
    })
}

/// Decodes raw `PKPaymentToken.paymentData` bytes into a [`PaymentResult`].
///
/// On the iOS Simulator, PassKit returns a zero-byte `paymentData` payload for test cards. On
/// physical devices, empty `paymentData` is treated as a failure.
#[cfg_attr(not(any(all(target_os = "ios", feature = "pay"), test)), allow(dead_code))]
pub(crate) fn decode_apple_payment_data(bytes: &[u8], is_simulator: bool) -> PaymentResult {
    if bytes.is_empty() {
        return if is_simulator {
            PaymentResult::Paid {
                token: String::new(),
            }
        } else {
            PaymentResult::Failed("Apple Pay returned empty payment data".into())
        };
    }
    match std::str::from_utf8(bytes) {
        Ok(token) => PaymentResult::Paid {
            token: token.to_owned(),
        },
        Err(_) => PaymentResult::Failed("Apple Pay returned non-UTF-8 payment data".into()),
    }
}

/// Validates and serializes a [`PaymentRequest`] into Google Pay API v2.0 JSON payloads.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn plan_google_pay(id: u64, request: &PaymentRequest) -> Result<GooglePayPlan, String> {
    request.validate()?;
    let gateway = request
        .google_gateway
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "google_gateway is required for Google Pay".to_owned())?;
    let gateway_merchant_id = request
        .google_gateway_merchant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "google_gateway_merchant_id is required for Google Pay".to_owned())?;
    let merchant_id = request
        .google_merchant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let environment = match request.environment {
        PaymentEnvironment::Test => GOOGLE_ENV_TEST,
        PaymentEnvironment::Production => {
            if merchant_id.is_none() {
                return Err(
                    "google_merchant_id is required for Google Pay in Production".to_owned(),
                );
            }
            GOOGLE_ENV_PRODUCTION
        }
        _ => GOOGLE_ENV_TEST,
    };
    let is_ready_json = build_is_ready_to_pay_json(&request.networks);
    let payment_data_json =
        build_payment_data_request_json(request, gateway, gateway_merchant_id, merchant_id)?;
    Ok(GooglePayPlan {
        id,
        environment,
        is_ready_json,
        payment_data_json,
    })
}

/// Builds a Google Pay API v2.0 `IsReadyToPayRequest` JSON string.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn build_is_ready_to_pay_json(networks: &[PaymentNetwork]) -> String {
    let mut out = String::with_capacity(192);
    out.push_str(r#"{"apiVersion":2,"apiVersionMinor":0,"allowedPaymentMethods":[{"type":"CARD","parameters":{"allowedAuthMethods":["PAN_ONLY","CRYPTOGRAM_3DS"],"allowedCardNetworks":"#);
    push_networks_json(&mut out, networks);
    out.push_str("}}]}");
    out
}

fn build_payment_data_request_json(
    request: &PaymentRequest,
    gateway: &str,
    gateway_merchant_id: &str,
    merchant_id: Option<&str>,
) -> Result<String, String> {
    let exp = request.effective_exponent();
    let total = request.effective_total()?;
    let country = request.country_code.trim().to_ascii_uppercase();
    let currency = request.currency_code.trim().to_ascii_uppercase();
    let total_price = format_minor_units(total.amount_minor, exp);

    let mut out = String::with_capacity(512);
    out.push_str(r#"{"apiVersion":2,"apiVersionMinor":0,"allowedPaymentMethods":[{"type":"CARD","parameters":{"allowedAuthMethods":["PAN_ONLY","CRYPTOGRAM_3DS"],"allowedCardNetworks":"#);
    push_networks_json(&mut out, &request.networks);
    out.push_str(r#"},"tokenizationSpecification":{"type":"PAYMENT_GATEWAY","parameters":{"gateway":"#);
    push_json_string(&mut out, gateway);
    out.push_str(r#","gatewayMerchantId":"#);
    push_json_string(&mut out, gateway_merchant_id);
    out.push_str(r#"}}}],"transactionInfo":{"totalPriceStatus":"FINAL","totalPriceLabel":"#);
    push_json_string(&mut out, &total.label);
    out.push_str(r#","totalPrice":"#);
    push_json_string(&mut out, &total_price);
    out.push_str(r#","currencyCode":"#);
    push_json_string(&mut out, &currency);
    out.push_str(r#","countryCode":"#);
    push_json_string(&mut out, &country);
    if !request.items.is_empty() {
        out.push_str(r#","displayItems":["#);
        for (i, item) in request.items.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let price = format_minor_units(item.amount_minor, exp);
            out.push_str(r#"{"label":"#);
            push_json_string(&mut out, item.label.trim());
            out.push_str(r#","type":"LINE_ITEM","price":"#);
            push_json_string(&mut out, &price);
            out.push('}');
        }
        out.push(']');
    }
    out.push('}');

    let merchant_name = request
        .merchant_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if merchant_name.is_some() || merchant_id.is_some() {
        out.push_str(r#","merchantInfo":{"#);
        let mut wrote = false;
        if let Some(name) = merchant_name {
            out.push_str(r#""merchantName":"#);
            push_json_string(&mut out, name);
            wrote = true;
        }
        if let Some(mid) = merchant_id {
            if wrote {
                out.push(',');
            }
            out.push_str(r#""merchantId":"#);
            push_json_string(&mut out, mid);
        }
        out.push('}');
    }
    out.push('}');
    Ok(out)
}

fn push_networks_json(out: &mut String, networks: &[PaymentNetwork]) {
    out.push('[');
    for (i, network) in networks.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_string(out, network.google_pay_code());
    }
    out.push(']');
}

fn push_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str(r#"\""#),
            '\\' => out.push_str(r"\\"),
            '\u{08}' => out.push_str(r"\b"),
            '\u{0C}' => out.push_str(r"\f"),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if (c as u32) < 0x20 => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Decodes the JNI wire status from `dev.rune.RuneView.nativePaymentResult`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn decode_android_status(status: i32, payload: Option<String>) -> PaymentResult {
    match status {
        STATUS_PAID => match payload {
            Some(token) if !token.is_empty() => PaymentResult::Paid { token },
            _ => PaymentResult::Failed("Google Pay returned an empty payment token".into()),
        },
        STATUS_CANCELLED => PaymentResult::Cancelled,
        STATUS_FAILED => {
            let msg = payload
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("payment failed")
                .to_owned();
            PaymentResult::Failed(msg)
        }
        other => PaymentResult::Failed(format!("unknown payment status ({other})")),
    }
}
