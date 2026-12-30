use super::plan::{
    GOOGLE_ENV_PRODUCTION, GOOGLE_ENV_TEST, STATUS_CANCELLED, STATUS_FAILED, STATUS_PAID,
    decode_android_status, decode_apple_payment_data, plan_apple_pay, plan_google_pay,
};
use super::*;
use crate::runtime::{Env, Runtime};
use crate::{Cx, El, Tx, el};

#[derive(Default)]
struct Shop {
    results: Vec<PaymentResult>,
}

fn empty_view(_: &Shop, _: &mut Cx<Shop>) -> El {
    el().size(120.0, 60.0)
}

fn new_rt() -> Runtime<Shop> {
    let mut rt = Runtime::new(Shop::default(), empty_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn zar_request() -> PaymentRequest {
    PaymentRequest::new("za", "zar")
        .merchant_name("Karoo Roasters")
        .apple_merchant_id("merchant.example.karoo")
        .google_gateway("paystack", "pk_test_example")
        .item("Flat White", 3800)
        .item("Discount", -300)
}

#[test]
fn size_invariants_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn iso_4217_and_minor_unit_formatting() {
    assert_eq!(iso_4217_exponent("ZAR"), 2);
    assert_eq!(iso_4217_exponent("zar"), 2);
    assert_eq!(iso_4217_exponent("USD"), 2);
    assert_eq!(iso_4217_exponent("JPY"), 0);
    assert_eq!(iso_4217_exponent("KRW"), 0);
    assert_eq!(iso_4217_exponent("BHD"), 3);
    assert_eq!(iso_4217_exponent("CLF"), 4);

    assert_eq!(format_minor_units(0, 2), "0.00");
    assert_eq!(format_minor_units(5, 2), "0.05");
    assert_eq!(format_minor_units(14999, 2), "149.99");
    assert_eq!(format_minor_units(-250, 2), "-2.50");
    assert_eq!(format_minor_units(500, 0), "500");
    assert_eq!(format_minor_units(-42, 0), "-42");
    assert_eq!(format_minor_units(1234, 3), "1.234");
    assert_eq!(format_minor_units(i64::MIN, 2), "-92233720368547758.08");
}

#[test]
fn payment_result_debug_redacts_token() {
    let res = PaymentResult::Paid {
        token: "secret-encrypted-payload-123".into(),
    };
    let dbg = format!("{res:?}");
    assert!(!dbg.contains("secret-encrypted-payload-123"), "got {dbg}");
    assert!(dbg.contains("<redacted, 28 bytes>"), "got {dbg}");
    assert_eq!(format!("{:?}", PaymentResult::Cancelled), "Cancelled");
}

#[test]
fn request_validation_and_dedup() {
    let req = zar_request()
        .networks([PaymentNetwork::Visa, PaymentNetwork::Visa, PaymentNetwork::Amex])
        .network(PaymentNetwork::Amex)
        .network(PaymentNetwork::Mastercard);
    assert_eq!(req.country_code, "ZA");
    assert_eq!(req.currency_code, "ZAR");
    assert_eq!(
        req.networks,
        vec![PaymentNetwork::Visa, PaymentNetwork::Amex, PaymentNetwork::Mastercard]
    );
    assert_eq!(req.validate(), Ok(()));
    assert_eq!(
        req.effective_total(),
        Ok(PaymentItem::new("Karoo Roasters", 3500))
    );

    assert!(PaymentRequest::new("ZAF", "ZAR").item("A", 100).validate().is_err());
    assert!(PaymentRequest::new("ZA", "ZA").item("A", 100).validate().is_err());
    assert!(PaymentRequest::new("ZA", "ZAR").validate().is_err());
    assert!(PaymentRequest::new("ZA", "ZAR").item(" ", 100).validate().is_err());
    assert!(PaymentRequest::new("ZA", "ZAR").item("A", -1).validate().is_err());
    assert!(PaymentRequest::new("ZA", "ZAR").item("A", 100).networks([]).validate().is_err());
    assert!(
        PaymentRequest::new("ZA", "ZAR")
            .item("A", 100)
            .currency_exponent(9)
            .validate()
            .is_err()
    );
    assert!(
        PaymentRequest::new("ZA", "ZAR")
            .item("A", i64::MAX)
            .item("B", 1)
            .validate()
            .is_err()
    );
    assert_eq!(
        PaymentRequest::new("ZA", "ZAR").total("Order", 0).validate(),
        Ok(())
    );
}

#[test]
fn apple_pay_plan_and_token_decoding() {
    let plan = plan_apple_pay(&zar_request()).expect("valid Apple Pay request");
    assert_eq!(plan.merchant_id, "merchant.example.karoo");
    assert_eq!(plan.country_code, "ZA");
    assert_eq!(plan.currency_code, "ZAR");
    assert_eq!(
        plan.summary_items,
        vec![
            ("Flat White".into(), "38.00".into()),
            ("Discount".into(), "-3.00".into()),
            ("Karoo Roasters".into(), "35.00".into()),
        ]
    );

    let missing_merchant = PaymentRequest::new("ZA", "ZAR").item("Tea", 2500);
    assert!(plan_apple_pay(&missing_merchant).is_err());

    assert_eq!(
        decode_apple_payment_data(br#"{"version":"EC_v1"}"#, false),
        PaymentResult::Paid {
            token: r#"{"version":"EC_v1"}"#.into(),
        }
    );
    assert_eq!(
        decode_apple_payment_data(b"", true),
        PaymentResult::Paid {
            token: String::new(),
        }
    );
    assert!(matches!(
        decode_apple_payment_data(b"", false),
        PaymentResult::Failed(_)
    ));
    assert!(matches!(
        decode_apple_payment_data(&[0xFF, 0xFE], false),
        PaymentResult::Failed(_)
    ));
}

#[test]
fn google_pay_plan_json_and_status_decoding() {
    let req = zar_request().item("Quote \"A\" \\ B\nC", 500);
    let plan = plan_google_pay(7, &req).expect("valid Google Pay request");
    assert_eq!(plan.id, 7);
    assert_eq!(plan.environment, GOOGLE_ENV_TEST);
    assert!(plan.is_ready_json.contains(r#""allowedCardNetworks":["VISA","MASTERCARD"]"#));
    assert!(plan.payment_data_json.contains(r#""currencyCode":"ZAR""#));
    assert!(plan.payment_data_json.contains(r#""countryCode":"ZA""#));
    assert!(plan.payment_data_json.contains(r#""totalPrice":"40.00""#));
    assert!(plan.payment_data_json.contains(r#""gateway":"paystack""#));
    assert!(plan.payment_data_json.contains(r#""gatewayMerchantId":"pk_test_example""#));
    assert!(plan.payment_data_json.contains(r#""label":"Quote \"A\" \\ B\nC""#));

    #[cfg(feature = "json")]
    {
        let parsed_ready: rune_json::Value =
            rune_json::parse_owned(&plan.is_ready_json).expect("valid isReadyToPay JSON");
        assert_eq!(parsed_ready["apiVersion"], 2);
        let parsed_data: rune_json::Value =
            rune_json::parse_owned(&plan.payment_data_json).expect("valid PaymentDataRequest JSON");
        assert_eq!(parsed_data["transactionInfo"]["totalPrice"], "40.00");
        assert_eq!(parsed_data["transactionInfo"]["currencyCode"], "ZAR");
        assert_eq!(parsed_data["merchantInfo"]["merchantName"], "Karoo Roasters");
    }

    // Production requires google_merchant_id.
    let prod_missing = zar_request().environment(PaymentEnvironment::Production);
    assert!(plan_google_pay(8, &prod_missing).is_err());
    let prod_ok = prod_missing.google_merchant_id("01234567890123456789");
    let prod_plan = plan_google_pay(8, &prod_ok).expect("valid production request");
    assert_eq!(prod_plan.environment, GOOGLE_ENV_PRODUCTION);
    assert!(prod_plan.payment_data_json.contains(r#""merchantId":"01234567890123456789""#));

    // Missing gateway fails.
    assert!(plan_google_pay(9, &PaymentRequest::new("ZA", "ZAR").item("Tea", 100)).is_err());

    // JNI wire decoding.
    assert_eq!(
        decode_android_status(STATUS_PAID, Some("tok_123".into())),
        PaymentResult::Paid {
            token: "tok_123".into(),
        }
    );
    assert!(matches!(
        decode_android_status(STATUS_PAID, Some(String::new())),
        PaymentResult::Failed(_)
    ));
    assert_eq!(
        decode_android_status(STATUS_CANCELLED, None),
        PaymentResult::Cancelled
    );
    assert_eq!(
        decode_android_status(STATUS_FAILED, Some("declined".into())),
        PaymentResult::Failed("declined".into())
    );
    assert!(matches!(
        decode_android_status(99, None),
        PaymentResult::Failed(_)
    ));
}

#[test]
fn headless_state_machine_paid_cancelled_failed_busy_and_stale() {
    let mut rt = new_rt();
    assert!(rt.resolve_payment(PaymentResult::Cancelled).is_err());

    let cases = [
        PaymentResult::Paid {
            token: "opaque-token".into(),
        },
        PaymentResult::Cancelled,
        PaymentResult::Failed("gateway unavailable".into()),
    ];
    for expected in cases {
        rt.update(|_, tx| {
            tx.pay(zar_request(), |s: &mut Shop, res, _| s.results.push(res));
        });
        assert!(rt.payment().is_some());
        rt.resolve_payment(expected.clone()).expect("open payment resolves");
        assert!(rt.payment().is_none());
        assert!(rt.core().keys_queued(), "resolved payment wakes next frame");
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.results.pop(), Some(expected));
    }

    // Concurrent request fails without disturbing the active sheet; stale id is ignored.
    rt.update(|_, tx| {
        tx.pay(zar_request(), |s: &mut Shop, res, _| s.results.push(res));
        tx.pay(zar_request(), |s: &mut Shop, res, _| s.results.push(res));
    });
    let (active_id, _) = rt.core_mut().take_payment().expect("first request taken");
    assert!(rt.core_mut().take_payment().is_none(), "shown once");
    assert!(!rt.core_mut().answer_payment(active_id + 99, PaymentResult::Cancelled));
    rt.frame(1.0 / 60.0);
    assert!(matches!(
        rt.state.results.as_slice(),
        [PaymentResult::Failed(msg)] if msg.contains("already open")
    ));
    rt.state.results.clear();

    // Teardown cancels the active sheet.
    rt.cancel_payments();
    assert!(rt.payment().is_none());
    assert_eq!(rt.state.results, vec![PaymentResult::Cancelled]);
}

#[test]
fn invalid_request_and_refuse_deliver_failed() {
    let mut rt = new_rt();
    rt.update(|_, tx| {
        tx.pay(PaymentRequest::new("ZA", "ZAR"), |s: &mut Shop, res, _| {
            s.results.push(res);
        });
    });
    assert!(rt.payment().is_none());
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.results.pop(), Some(PaymentResult::Failed(_))));

    rt.update(|_, tx| {
        tx.pay(zar_request(), |s: &mut Shop, res, _| s.results.push(res));
    });
    assert!(rt.core_mut().refuse_payment("unsupported host"));
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.results.pop(),
        Some(PaymentResult::Failed("unsupported host".into()))
    );
}

#[test]
fn desktop_availability_is_false_without_mobile_backend() {
    assert!(!available_for(&[]));
    #[cfg(not(all(any(target_os = "ios", target_os = "android"), feature = "pay")))]
    {
        assert!(!available());
        assert!(!available_for(&[PaymentNetwork::Visa]));
    }
}

#[test]
fn android_kotlin_payment_contract_stays_wired() {
    let activity = include_str!("../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view = include_str!("../../android/src/main/java/dev/rune/RuneView.kt");
    let payment = include_str!("../../android/src/main/java/dev/rune/RunePayment.kt");

    assert!(activity.contains("REQUEST_CODE_PAYMENT: Int = 0x5268"));
    assert!(activity.contains("payment.onActivityResult(requestCode, resultCode, data)"));
    assert!(activity.contains("runeView.onPayment ="));
    assert!(view.contains("fun startPayment("));
    assert!(view.contains("private external fun nativePaymentResult(requestId: Long, status: Int, value: String?)"));
    assert!(view.contains("private const val PAYMENT_PAID = 0"));
    assert!(view.contains("private const val PAYMENT_CANCELLED = 1"));
    assert!(view.contains("private const val PAYMENT_FAILED = 2"));
    assert!(payment.contains("com.google.android.gms.wallet.Wallet"));
    assert!(payment.contains("tokenizationData"));
    assert!(!payment.contains("import com.google.android.gms"));
}
