//! Token-only platform payment sheets: [`Tx::pay`] and [`PaymentRequest`].
//!
//! A handler queues a [`PaymentRequest`]; the host presents the native payment sheet (Apple Pay
//! via `PKPaymentAuthorizationController` on iOS, Google Pay via `PaymentsClient` on Android)
//! and returns an opaque payment token in [`PaymentResult::Paid`]. Rune never reads or stores card
//! numbers; apps forward the token to their own server and payment gateway.
//!
//! Native backends are strictly opt-in behind `rune`'s `pay` Cargo feature (off by default so
//! default builds never link `PassKit.framework`). On Android, Rune invokes
//! `com.google.android.gms:play-services-wallet` reflectively when the host app bundles it, or
//! delegates to a custom `RuneView.onPayment` hook; no Play Services AAR is bundled by Rune.
//! Desktop, web, overlays, and builds without `pay` answer [`PaymentResult::Failed`].
//!
//! In headless runs and tests, the request stays open until
//! `Runtime::resolve_payment` answers it.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::Tx;

/// Maximum fractional digits accepted by [`PaymentRequest::currency_exponent`].
pub const MAX_CURRENCY_EXPONENT: u8 = 8;

/// Card network accepted by a [`PaymentRequest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PaymentNetwork {
    /// Visa.
    Visa,
    /// Mastercard.
    Mastercard,
    /// American Express.
    Amex,
    /// Discover.
    Discover,
    /// JCB.
    Jcb,
    /// Interac.
    Interac,
}

impl PaymentNetwork {
    /// Default networks used by [`PaymentRequest::new`]: Visa and Mastercard.
    pub const fn default_networks() -> [Self; 2] {
        [Self::Visa, Self::Mastercard]
    }

    /// Google Pay API v2.0 `allowedCardNetworks` identifier.
    pub const fn google_pay_code(self) -> &'static str {
        match self {
            Self::Visa => "VISA",
            Self::Mastercard => "MASTERCARD",
            Self::Amex => "AMEX",
            Self::Discover => "DISCOVER",
            Self::Jcb => "JCB",
            Self::Interac => "INTERAC",
        }
    }
}

/// Target environment for Google Pay's `PaymentsClient`.
///
/// Defaults to [`PaymentEnvironment::Test`] so development builds cannot accidentally charge live
/// cards. On iOS, Apple Pay selects sandbox vs. production from the app's provisioning profile and
/// Apple Pay entitlement rather than this field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PaymentEnvironment {
    /// Google Pay `WalletConstants.ENVIRONMENT_TEST` (returns non-chargeable test tokens).
    #[default]
    Test,
    /// Google Pay `WalletConstants.ENVIRONMENT_PRODUCTION` (requires
    /// [`PaymentRequest::google_merchant_id`]).
    Production,
}

/// One labeled line item or total on a [`PaymentRequest`], in integer minor currency units.
///
/// For example, in `ZAR` or `USD` (exponent 2), `1999` represents `19.99`. Line items may be
/// negative (such as discounts), while the final total must be zero or positive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaymentItem {
    /// Human-readable label shown on the payment sheet.
    pub label: String,
    /// Signed amount in integer minor units of the request's currency.
    pub amount_minor: i64,
}

impl PaymentItem {
    /// Creates a payment item with `label` and `amount_minor` in integer minor units.
    pub fn new(label: impl Into<String>, amount_minor: i64) -> Self {
        Self::new_inner(label.into(), amount_minor)
    }

    fn new_inner(label: String, amount_minor: i64) -> Self {
        Self {
            label,
            amount_minor,
        }
    }
}

/// Request passed to [`Tx::pay`].
///
/// Construct with [`PaymentRequest::new`] and chain builder methods. Amounts are always integer
/// minor units (for example, `14999` for `R 149.99` in `ZAR`) so decimal formatting never goes
/// through floating point.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PaymentRequest {
    /// ISO 3166-1 alpha-2 merchant country code (for example `"ZA"` or `"US"`).
    pub country_code: String,
    /// ISO 4217 alpha-3 currency code (for example `"ZAR"`, `"USD"`, or `"JPY"`).
    pub currency_code: String,
    /// Optional override for the currency's minor-unit decimal places (`0..=8`).
    /// When `None`, [`iso_4217_exponent`] is used.
    pub currency_exponent: Option<u8>,
    /// Optional merchant display name (shown in Google Pay `merchantInfo` and used as the default
    /// total label when [`Self::total`] is omitted).
    pub merchant_name: Option<String>,
    /// Apple Pay merchant identifier (for example `"merchant.com.example.shop"`). Required on iOS.
    pub apple_merchant_id: Option<String>,
    /// Google Pay `PAYMENT_GATEWAY` identifier (for example `"stripe"`, `"paystack"`, or
    /// `"example"`). Required on Android.
    pub google_gateway: Option<String>,
    /// Merchant identifier assigned by [`Self::google_gateway`]. Required on Android.
    pub google_gateway_merchant_id: Option<String>,
    /// Google-assigned merchant ID. Required on Android when [`Self::environment`] is
    /// [`PaymentEnvironment::Production`].
    pub google_merchant_id: Option<String>,
    /// Google Pay environment (defaults to [`PaymentEnvironment::Test`]).
    pub environment: PaymentEnvironment,
    /// Line items displayed on the payment sheet.
    pub items: Vec<PaymentItem>,
    /// Optional explicit grand total. When `None`, the total is the checked sum of [`Self::items`],
    /// labeled with [`Self::merchant_name`] (or `"Total"`).
    pub total: Option<PaymentItem>,
    /// Accepted card networks (defaults to Visa and Mastercard).
    pub networks: Vec<PaymentNetwork>,
}

impl PaymentRequest {
    /// Creates a payment request for an ISO 3166-1 alpha-2 `country_code` and ISO 4217 alpha-3
    /// `currency_code` (both trimmed and ASCII-uppercased).
    pub fn new(country_code: impl Into<String>, currency_code: impl Into<String>) -> Self {
        Self::new_inner(country_code.into(), currency_code.into())
    }

    fn new_inner(country_code: String, currency_code: String) -> Self {
        crate::el::used::mark_payment();
        Self {
            country_code: country_code.trim().to_ascii_uppercase(),
            currency_code: currency_code.trim().to_ascii_uppercase(),
            currency_exponent: None,
            merchant_name: None,
            apple_merchant_id: None,
            google_gateway: None,
            google_gateway_merchant_id: None,
            google_merchant_id: None,
            environment: PaymentEnvironment::Test,
            items: Vec::new(),
            total: None,
            networks: PaymentNetwork::default_networks().to_vec(),
        }
    }

    /// Sets the merchant display name.
    pub fn merchant_name(mut self, name: impl Into<String>) -> Self {
        self.merchant_name = Some(name.into());
        self
    }

    /// Sets the Apple Pay merchant identifier (required on iOS).
    pub fn apple_merchant_id(mut self, id: impl Into<String>) -> Self {
        self.apple_merchant_id = Some(id.into());
        self
    }

    /// Sets the Google Pay gateway and gateway merchant identifier (required on Android).
    pub fn google_gateway(
        mut self,
        gateway: impl Into<String>,
        gateway_merchant_id: impl Into<String>,
    ) -> Self {
        self.google_gateway = Some(gateway.into());
        self.google_gateway_merchant_id = Some(gateway_merchant_id.into());
        self
    }

    /// Sets the Google-assigned merchant ID (required on Android in
    /// [`PaymentEnvironment::Production`]).
    pub fn google_merchant_id(mut self, id: impl Into<String>) -> Self {
        self.google_merchant_id = Some(id.into());
        self
    }

    /// Sets the Google Pay environment (`Test` or `Production`).
    pub fn environment(mut self, environment: PaymentEnvironment) -> Self {
        self.environment = environment;
        self
    }

    /// Overrides the currency's minor-unit decimal places (`0..=8`).
    pub fn currency_exponent(mut self, exponent: u8) -> Self {
        self.currency_exponent = Some(exponent);
        self
    }

    /// Appends a line item in integer minor currency units.
    pub fn item(mut self, label: impl Into<String>, amount_minor: i64) -> Self {
        self.items.push(PaymentItem::new(label, amount_minor));
        self
    }

    /// Replaces the line items.
    pub fn items(mut self, items: impl IntoIterator<Item = PaymentItem>) -> Self {
        self.items = items.into_iter().collect();
        self
    }

    /// Sets an explicit grand total line in integer minor currency units.
    pub fn total(mut self, label: impl Into<String>, amount_minor: i64) -> Self {
        self.total = Some(PaymentItem::new(label, amount_minor));
        self
    }

    /// Appends a supported card network if it is not already listed.
    pub fn network(mut self, network: PaymentNetwork) -> Self {
        if !self.networks.contains(&network) {
            self.networks.push(network);
        }
        self
    }

    /// Replaces the supported card networks, preserving first-seen order without duplicates.
    pub fn networks(mut self, networks: impl IntoIterator<Item = PaymentNetwork>) -> Self {
        self.networks.clear();
        for network in networks {
            if !self.networks.contains(&network) {
                self.networks.push(network);
            }
        }
        self
    }

    /// Returns the minor-unit decimal exponent used to format amounts for this request.
    pub fn effective_exponent(&self) -> u8 {
        self.currency_exponent
            .unwrap_or_else(|| iso_4217_exponent(&self.currency_code))
    }

    /// Returns the explicit [`Self::total`], or the checked sum of [`Self::items`].
    pub fn effective_total(&self) -> Result<PaymentItem, String> {
        if let Some(total) = &self.total {
            return Ok(PaymentItem {
                label: total.label.trim().to_owned(),
                amount_minor: total.amount_minor,
            });
        }
        if self.items.is_empty() {
            return Err("payment request must include at least one item or a total".into());
        }
        let mut sum: i64 = 0;
        for item in &self.items {
            sum = sum
                .checked_add(item.amount_minor)
                .ok_or_else(|| "payment item amounts overflow i64".to_owned())?;
        }
        let label = self
            .merchant_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Total")
            .to_owned();
        Ok(PaymentItem {
            label,
            amount_minor: sum,
        })
    }

    /// Validates platform-independent request fields.
    ///
    /// Platform-specific merchant credentials (`apple_merchant_id` on iOS, `google_gateway` /
    /// `google_gateway_merchant_id` / `google_merchant_id` on Android) are checked by the target
    /// host when presenting the sheet so single-platform apps need not supply dummy values for the
    /// other platform.
    pub fn validate(&self) -> Result<(), String> {
        if self.country_code.len() != 2
            || !self.country_code.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return Err("country_code must be a 2-letter ISO 3166-1 alpha-2 code".into());
        }
        if self.currency_code.len() != 3
            || !self.currency_code.bytes().all(|b| b.is_ascii_alphabetic())
        {
            return Err("currency_code must be a 3-letter ISO 4217 alpha-3 code".into());
        }
        if let Some(exp) = self.currency_exponent
            && exp > MAX_CURRENCY_EXPONENT
        {
            return Err(format!(
                "currency_exponent must be at most {MAX_CURRENCY_EXPONENT}"
            ));
        }
        if self.networks.is_empty() {
            return Err("payment request must include at least one supported network".into());
        }
        for item in &self.items {
            if item.label.trim().is_empty() {
                return Err("payment item label must not be empty".into());
            }
        }
        let total = self.effective_total()?;
        if total.label.is_empty() {
            return Err("payment total label must not be empty".into());
        }
        if total.amount_minor < 0 {
            return Err("payment total amount must not be negative".into());
        }
        Ok(())
    }
}

/// Returns the standard ISO 4217 minor-unit exponent for `currency_code` (ASCII case-insensitive).
///
/// Zero-decimal currencies (such as `JPY` and `KRW`) return `0`, three-decimal currencies (such as
/// `BHD` and `KWD`) return `3`, `CLF` and `UYW` return `4`, and all other codes (including `ZAR`,
/// `USD`, `EUR`, and `GBP`) return `2`.
pub fn iso_4217_exponent(currency_code: &str) -> u8 {
    let bytes = currency_code.trim().as_bytes();
    if bytes.len() != 3 {
        return 2;
    }
    let upper = [
        bytes[0].to_ascii_uppercase(),
        bytes[1].to_ascii_uppercase(),
        bytes[2].to_ascii_uppercase(),
    ];
    match &upper {
        b"BIF" | b"CLP" | b"DJF" | b"GNF" | b"ISK" | b"JPY" | b"KMF" | b"KRW" | b"PYG"
        | b"RWF" | b"UGX" | b"UYI" | b"VND" | b"VUV" | b"XAF" | b"XOF" | b"XPF" => 0,
        b"BHD" | b"IQD" | b"JOD" | b"KWD" | b"LYD" | b"OMR" | b"TND" => 3,
        b"CLF" | b"UYW" => 4,
        _ => 2,
    }
}

/// Formats `amount_minor` as a locale-independent POSIX decimal string (`.` separator, no
/// grouping) with `exponent` fractional digits, using exact integer arithmetic.
pub fn format_minor_units(amount_minor: i64, exponent: u8) -> String {
    let neg = amount_minor < 0;
    let abs = amount_minor.unsigned_abs();
    let exp = usize::from(exponent.min(MAX_CURRENCY_EXPONENT));
    if exp == 0 {
        return if neg {
            format!("-{abs}")
        } else {
            abs.to_string()
        };
    }
    let scale = 10u64.pow(exp as u32);
    let whole = abs / scale;
    let frac = abs % scale;
    if neg {
        format!("-{whole}.{frac:0exp$}")
    } else {
        format!("{whole}.{frac:0exp$}")
    }
}

/// Outcome delivered to [`Tx::pay`]'s callback.
///
/// [`fmt::Debug`] redacts [`PaymentResult::Paid::token`] so payment payloads are not accidentally
/// written to logs or panic output.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PaymentResult {
    /// The user authorized payment. `token` is the opaque platform payment payload to send to your
    /// server and payment gateway:
    ///
    /// - **iOS (Apple Pay):** UTF-8 `PKPaymentToken.paymentData` JSON (empty on the iOS Simulator,
    ///   where PassKit does not produce an encrypted payload).
    /// - **Android (Google Pay):** `paymentMethodData.tokenizationData.token` extracted from
    ///   `PaymentData.toJson()`.
    Paid {
        /// Opaque encrypted payment token.
        token: String,
    },
    /// The user dismissed the payment sheet, or the hosting window closed before completion.
    Cancelled,
    /// The request was invalid, unavailable on this platform/build, or rejected by the OS sheet.
    Failed(String),
}

impl fmt::Debug for PaymentResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Paid { token } => f
                .debug_struct("Paid")
                .field("token", &format_args!("<redacted, {} bytes>", token.len()))
                .finish(),
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Failed(reason) => f.debug_tuple("Failed").field(reason).finish(),
        }
    }
}

#[doc(hidden)]
pub type AnswerFn = Box<dyn FnOnce(crate::states::States<'_>, PaymentResult, &mut Tx)>;

#[doc(hidden)]
pub struct Request {
    pub request: PaymentRequest,
    pub on_result: AnswerFn,
}

/// A `Tx`'s payment request. `Tx` is `Clone`; clones share the request and the runtime takes it
/// once.
#[derive(Clone)]
#[doc(hidden)]
pub struct Call(Rc<RefCell<Option<Request>>>);

impl Call {
    #[doc(hidden)]
    pub fn take(&self) -> Option<Request> {
        self.0.borrow_mut().take()
    }
}

impl fmt::Debug for Call {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let req = self.0.borrow();
        f.debug_tuple("PaymentCall")
            .field(&req.as_ref().map(|r| &r.request))
            .finish()
    }
}

/// The runtime's pending payment request, from request until its fenced answer is queued.
#[doc(hidden)]
pub struct Pending {
    pub id: u64,
    pub request: PaymentRequest,
}

/// State machine for the runtime's single active payment sheet.
#[derive(Default)]
#[doc(hidden)]
pub enum PaymentState {
    #[default]
    Idle,
    Requested(Box<Pending>),
    Showing(Box<Pending>),
}

/// Per-runtime payment state and id-fenced callback table stored in `HostState`.
#[derive(Default)]
#[doc(hidden)]
pub struct Payments {
    state: PaymentState,
    next: u64,
    answers: Vec<(u64, AnswerFn)>,
}

impl Payments {
    #[doc(hidden)]
    pub fn alloc_id(&mut self, on_result: AnswerFn) -> u64 {
        self.next += 1;
        let id = self.next;
        self.answers.push((id, on_result));
        id
    }

    #[doc(hidden)]
    pub fn pending(&self) -> Option<&Pending> {
        match &self.state {
            PaymentState::Idle => None,
            PaymentState::Requested(p) | PaymentState::Showing(p) => Some(p),
        }
    }

    #[doc(hidden)]
    pub fn is_open(&self) -> bool {
        !matches!(self.state, PaymentState::Idle)
    }

    #[doc(hidden)]
    pub fn set_requested(&mut self, id: u64, request: PaymentRequest) {
        self.state = PaymentState::Requested(Box::new(Pending { id, request }));
    }

    /// Marks a `Requested` payment sheet as `Showing` and returns it once.
    #[doc(hidden)]
    pub fn show(&mut self) -> Option<&Pending> {
        if !matches!(self.state, PaymentState::Requested(_)) {
            return None;
        }
        let PaymentState::Requested(p) = std::mem::take(&mut self.state) else {
            unreachable!()
        };
        self.state = PaymentState::Showing(p);
        self.pending()
    }

    /// Closes the pending payment sheet iff its request id matches `id`.
    #[doc(hidden)]
    pub fn accept_answer(&mut self, id: u64) -> bool {
        if self.pending().is_some_and(|p| p.id == id) {
            self.state = PaymentState::Idle;
            true
        } else {
            false
        }
    }

    /// Removes whatever payment sheet is `Requested` or `Showing` so teardown can cancel it.
    #[doc(hidden)]
    pub fn take_pending(&mut self) -> Option<Box<Pending>> {
        match std::mem::take(&mut self.state) {
            PaymentState::Idle => None,
            PaymentState::Requested(p) | PaymentState::Showing(p) => Some(p),
        }
    }

    #[doc(hidden)]
    pub fn take_callback(&mut self, id: u64) -> Option<AnswerFn> {
        let i = self.answers.iter().position(|(req, _)| *req == id)?;
        Some(self.answers.remove(i).1)
    }

    #[doc(hidden)]
    pub fn pending_callback_count(&self) -> usize {
        self.answers.len()
    }

    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.state = PaymentState::Idle;
        self.answers.clear();
    }
}

impl Tx {
    /// Present the platform payment sheet (Apple Pay on iOS, Google Pay on Android) once this
    /// handler's frame finishes, delivering an opaque payment token in [`PaymentResult::Paid`].
    ///
    /// One payment sheet runs at a time per runtime: a second call while one is open answers
    /// [`PaymentResult::Failed`] without disturbing the active sheet. Requires `rune`'s opt-in
    /// `pay` feature on iOS (links `PassKit.framework`) and Android (reflectively calls
    /// `com.google.android.gms:play-services-wallet` when bundled by the host app, or invokes
    /// `RuneView.onPayment`). Desktop, web, overlays, and builds without `pay` answer
    /// [`PaymentResult::Failed`].
    ///
    /// On iOS, this one-shot API completes PassKit's authorization callback as soon as the opaque
    /// token is read and delivers [`PaymentResult::Paid`] after the sheet finishes; verify and
    /// capture the token on your own server and handle any gateway decline in your app UI.
    pub fn pay<S: 'static>(
        &mut self,
        request: PaymentRequest,
        on_result: impl FnOnce(&mut S, PaymentResult, &mut Tx) + 'static,
    ) {
        crate::el::used::mark_payment();
        let on_result: AnswerFn = Box::new(move |s, result, tx| {
            if let Some(s) = s.cast::<S>() {
                on_result(s, result, tx);
            }
        });
        self.cold_mut()
            .payments
            .push(Call(Rc::new(RefCell::new(Some(Request {
                request,
                on_result,
            })))));
    }
}
