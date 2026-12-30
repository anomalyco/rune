//! Opt-in iOS Apple Pay sheet (`PKPaymentAuthorizationController` in `PassKit`).
//!
//! Compiled and linked only when `rune`'s `pay` Cargo feature is enabled so default builds never
//! link `PassKit.framework`. Uses only public PassKit, Foundation, and UIKit APIs.

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};

use rune_objc::foundation::{NSData, NSMutableArray, NSString, NSThread};
use rune_objc::{
    AnyObject, BOOL, Block, Class, RcBlock, Retained, Sel, autoreleasepool, class, from_objc_bool,
    lookup_class, msg_send, sel,
};

use crate::pay::plan::{ApplePayPlan, decode_apple_payment_data, plan_apple_pay};
use crate::pay::{PaymentNetwork, PaymentRequest, PaymentResult};
use crate::platform::main_queue;

use super::display_link::WakeSlot;
use super::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, read_boxed_ivars,
    rune_subclass,
};
use super::view::deliver_payment_answer;

#[link(name = "PassKit", kind = "framework")]
unsafe extern "C" {
    static PKPaymentNetworkVisa: *const AnyObject;
    static PKPaymentNetworkMasterCard: *const AnyObject;
    static PKPaymentNetworkAmex: *const AnyObject;
    static PKPaymentNetworkDiscover: *const AnyObject;
    static PKPaymentNetworkJCB: *const AnyObject;
    static PKPaymentNetworkInterac: *const AnyObject;
}

/// `PKMerchantCapability3DS` (`1 << 0`).
const PK_MERCHANT_CAPABILITY_3DS: usize = 1 << 0;
/// `PKPaymentAuthorizationStatusSuccess`.
const PK_AUTH_STATUS_SUCCESS: isize = 0;
/// `PKPaymentAuthorizationStatusFailure`.
const PK_AUTH_STATUS_FAILURE: isize = 1;

fn network_symbol(network: PaymentNetwork) -> *const AnyObject {
    // SAFETY: PassKit exports these `PKPaymentNetwork` (`NSString * const`) globals for the
    // lifetime of the process when `PassKit.framework` is linked.
    unsafe {
        match network {
            PaymentNetwork::Visa => PKPaymentNetworkVisa,
            PaymentNetwork::Mastercard => PKPaymentNetworkMasterCard,
            PaymentNetwork::Amex => PKPaymentNetworkAmex,
            PaymentNetwork::Discover => PKPaymentNetworkDiscover,
            PaymentNetwork::Jcb => PKPaymentNetworkJCB,
            PaymentNetwork::Interac => PKPaymentNetworkInterac,
            _ => ptr::null(),
        }
    }
}

fn build_networks_array(networks: &[PaymentNetwork]) -> Retained<NSMutableArray> {
    let arr = NSMutableArray::new();
    for &network in networks {
        let sym = network_symbol(network);
        if !sym.is_null() {
            // SAFETY: `arr` is a live `NSMutableArray` and `sym` is a non-null `NSString *`.
            unsafe {
                let _: () = msg_send![&*arr, addObject: sym];
            }
        }
    }
    arr
}

/// Returns `PKPaymentAuthorizationController.canMakePayments()`.
pub(crate) fn available() -> bool {
    let Some(cls) = lookup_class(c"PKPaymentAuthorizationController") else {
        return false;
    };
    autoreleasepool(|| {
        // SAFETY: `+[PKPaymentAuthorizationController canMakePayments]` is a public class method.
        let ok: BOOL = unsafe { msg_send![cls, canMakePayments] };
        from_objc_bool(ok)
    })
}

/// Returns `PKPaymentAuthorizationController.canMakePaymentsUsingNetworks:`.
pub(crate) fn available_for(networks: &[PaymentNetwork]) -> bool {
    if networks.is_empty() {
        return false;
    }
    let Some(cls) = lookup_class(c"PKPaymentAuthorizationController") else {
        return false;
    };
    autoreleasepool(|| {
        let arr = build_networks_array(networks);
        // SAFETY: `+[PKPaymentAuthorizationController canMakePaymentsUsingNetworks:]` accepts a
        // live `NSArray<PKPaymentNetwork> *`.
        let ok: BOOL = unsafe { msg_send![cls, canMakePaymentsUsingNetworks: arr.as_objc_ptr()] };
        from_objc_bool(ok)
    })
}

struct DelegateState {
    outcome: Option<PaymentResult>,
    delivered: bool,
}

struct PaymentShared {
    id: u64,
    slot: Arc<WakeSlot>,
    state: Mutex<DelegateState>,
}

impl PaymentShared {
    fn new(id: u64, slot: Arc<WakeSlot>) -> Arc<Self> {
        Arc::new(Self {
            id,
            slot,
            state: Mutex::new(DelegateState {
                outcome: None,
                delivered: false,
            }),
        })
    }

    fn is_pending(&self) -> bool {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        !guard.delivered
    }

    fn disarm(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.delivered = true;
        guard.outcome = None;
    }

    fn record_outcome(&self, outcome: PaymentResult) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.delivered {
            guard.outcome = Some(outcome);
        }
    }

    fn finish_with_fallback(&self, fallback: PaymentResult) {
        let result = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.delivered {
                return;
            }
            guard.delivered = true;
            guard.outcome.take().unwrap_or(fallback)
        };
        let slot = Arc::clone(&self.slot);
        let id = self.id;
        // Always hop through the main queue so PassKit callbacks invoked on background queues or
        // synchronously during `presentWithCompletion:` never re-enter `ViewCell::inner`.
        main_queue::on_main(move || {
            if let Some(view) = slot.upgrade() {
                // SAFETY: running on the main queue with a strongly retained live `RuneView`.
                unsafe { deliver_payment_answer(&view, id, result) };
            }
        });
    }
}

struct PaymentDelegateIvars {
    shared: Arc<PaymentShared>,
}

/// Retains an active `PKPaymentAuthorizationController` and its weak-referenced delegate until
/// dismissal or `RuneView` teardown.
pub(super) struct ActivePayment {
    pub(super) id: u64,
    shared: Arc<PaymentShared>,
    _delegate: Retained<AnyObject>,
    controller: Retained<AnyObject>,
}

impl ActivePayment {
    pub(super) fn is_pending(&self) -> bool {
        self.shared.is_pending()
    }

    pub(super) fn dismiss_and_cleanup(self) {
        self.shared.disarm();
        // SAFETY: `self.controller` is a live `PKPaymentAuthorizationController` on the main
        // thread; clearing its weak delegate prevents late callbacks after teardown.
        unsafe {
            let _: () = msg_send![&*self.controller, setDelegate: ptr::null::<AnyObject>()];
            let _: () =
                msg_send![&*self.controller, dismissWithCompletion: ptr::null::<AnyObject>()];
        }
    }
}

unsafe fn make_auth_result(status: isize) -> Option<Retained<AnyObject>> {
    let cls = lookup_class(c"PKPaymentAuthorizationResult")?;
    // SAFETY: `[[PKPaymentAuthorizationResult alloc] initWithStatus:errors:]` returns `+1`.
    let raw: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, initWithStatus: status, errors: ptr::null::<AnyObject>()]
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family (or null).
    unsafe { Retained::from_retained(raw) }
}

unsafe fn read_payment_token(payment: *mut AnyObject) -> PaymentResult {
    if payment.is_null() {
        return PaymentResult::Failed("Apple Pay returned a null payment".into());
    }
    // SAFETY: `payment` is a live `PKPayment *` supplied by PassKit for the duration of the
    // delegate callback; `token` returns `PKPaymentToken *` and `paymentData` returns `NSData *`.
    let bytes = unsafe {
        let token: *mut AnyObject = msg_send![payment, token];
        if token.is_null() {
            return PaymentResult::Failed("Apple Pay returned a null payment token".into());
        }
        let data: *const NSData = msg_send![token, paymentData];
        if data.is_null() {
            Vec::new()
        } else {
            (*data).to_vec()
        }
    };
    decode_apple_payment_data(&bytes, cfg!(target_abi = "sim"))
}

extern "C-unwind" fn did_authorize_payment(
    this: *mut AnyObject,
    _cmd: Sel,
    _controller: *mut AnyObject,
    payment: *mut AnyObject,
    handler: *mut Block<dyn Fn(*mut AnyObject)>,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        autoreleasepool(|| {
            // SAFETY: `payment` is valid for this delegate callback.
            let outcome = unsafe { read_payment_token(payment) };
            let status = if matches!(outcome, PaymentResult::Paid { .. }) {
                PK_AUTH_STATUS_SUCCESS
            } else {
                PK_AUTH_STATUS_FAILURE
            };
            // SAFETY: `this` is a live `RuneIosPaymentDelegate` whose ivars hold an `Arc`.
            if let Some(ivars) = unsafe { read_boxed_ivars::<PaymentDelegateIvars>(this) } {
                ivars.shared.record_outcome(outcome);
            }
            if !handler.is_null() {
                // SAFETY: `handler` is PassKit's non-null completion block taking
                // `PKPaymentAuthorizationResult *`.
                unsafe {
                    if let Some(auth_result) = make_auth_result(status) {
                        (*handler).call((auth_result.as_ptr(),));
                    }
                }
            }
        });
    }));
    if res.is_err() {
        rune_core::eprintln_lossy!("rune: Apple Pay didAuthorizePayment delegate panicked");
    }
}

extern "C-unwind" fn did_finish(
    this: *mut AnyObject,
    _cmd: Sel,
    controller: *mut AnyObject,
) {
    let res = catch_unwind(AssertUnwindSafe(|| {
        autoreleasepool(|| {
            if !controller.is_null() {
                // SAFETY: `controller` is the live `PKPaymentAuthorizationController` passed by
                // PassKit.
                unsafe {
                    let _: () =
                        msg_send![controller, dismissWithCompletion: ptr::null::<AnyObject>()];
                }
            }
            // SAFETY: `this` is a live `RuneIosPaymentDelegate` whose ivars hold an `Arc`.
            if let Some(ivars) = unsafe { read_boxed_ivars::<PaymentDelegateIvars>(this) } {
                ivars.shared.finish_with_fallback(PaymentResult::Cancelled);
            }
        });
    }));
    if res.is_err() {
        rune_core::eprintln_lossy!("rune: Apple Pay didFinish delegate panicked");
    }
}

extern "C-unwind" fn presentation_window(
    this: *mut AnyObject,
    _cmd: Sel,
    _controller: *mut AnyObject,
) -> *mut AnyObject {
    if !NSThread::is_main_thread() {
        return ptr::null_mut();
    }
    // SAFETY: `this` is a live `RuneIosPaymentDelegate` on the main thread.
    let Some(ivars) = (unsafe { read_boxed_ivars::<PaymentDelegateIvars>(this) }) else {
        return ptr::null_mut();
    };
    let Some(view) = ivars.shared.slot.upgrade() else {
        return ptr::null_mut();
    };
    // SAFETY: `view` is a live `UIView` on the main thread; `-[UIView window]` returns an
    // autoreleased/borrowed `UIWindow *` (or nil).
    unsafe { msg_send![&*view, window] }
}

fn payment_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosPaymentDelegate", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match `PKPaymentAuthorizationControllerDelegate` and
        // `NSObject.dealloc`.
        unsafe {
            add_method!(
                builder,
                sel!(paymentAuthorizationController:didAuthorizePayment:handler:),
                c"v@:@@@?",
                did_authorize_payment => extern "C-unwind" fn(
                    *mut AnyObject,
                    Sel,
                    *mut AnyObject,
                    *mut AnyObject,
                    *mut Block<dyn Fn(*mut AnyObject)>,
                )
            );
            add_method!(
                builder,
                sel!(paymentAuthorizationControllerDidFinish:),
                c"v@:@",
                did_finish => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(presentationWindowForPaymentAuthorizationController:),
                c"@@:@",
                presentation_window => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *mut AnyObject
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<PaymentDelegateIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

unsafe fn build_pk_request(plan: &ApplePayPlan) -> Result<Retained<AnyObject>, String> {
    let req_cls = lookup_class(c"PKPaymentRequest")
        .ok_or_else(|| "PKPaymentRequest is unavailable".to_owned())?;
    let item_cls = lookup_class(c"PKPaymentSummaryItem")
        .ok_or_else(|| "PKPaymentSummaryItem is unavailable".to_owned())?;
    let dec_cls = class!(NSDecimalNumber);

    // SAFETY: constructing a `PKPaymentRequest` and `PKPaymentSummaryItem` array using public
    // PassKit and Foundation methods inside an autorelease pool.
    unsafe {
        let raw_req: *mut AnyObject = {
            let alloc: *mut AnyObject = msg_send![req_cls, alloc];
            msg_send![alloc, init]
        };
        let req = Retained::from_retained(raw_req)
            .ok_or_else(|| "failed to allocate PKPaymentRequest".to_owned())?;

        let merchant = NSString::from_str(&plan.merchant_id);
        let country = NSString::from_str(&plan.country_code);
        let currency = NSString::from_str(&plan.currency_code);
        let networks = build_networks_array(&plan.networks);
        let items = NSMutableArray::new();
        for (label, amount_str) in &plan.summary_items {
            let ns_label = NSString::from_str(label);
            let ns_amount = NSString::from_str(amount_str);
            let decimal: *mut AnyObject =
                msg_send![dec_cls, decimalNumberWithString: ns_amount.as_objc_ptr()];
            if decimal.is_null() {
                return Err(format!("invalid payment amount `{amount_str}`"));
            }
            let summary: *mut AnyObject = msg_send![
                item_cls,
                summaryItemWithLabel: ns_label.as_objc_ptr(),
                amount: decimal
            ];
            if summary.is_null() {
                return Err("failed to allocate PKPaymentSummaryItem".into());
            }
            let _: () = msg_send![&*items, addObject: summary];
        }

        let _: () = msg_send![&*req, setMerchantIdentifier: merchant.as_objc_ptr()];
        let _: () = msg_send![&*req, setCountryCode: country.as_objc_ptr()];
        let _: () = msg_send![&*req, setCurrencyCode: currency.as_objc_ptr()];
        let _: () = msg_send![&*req, setSupportedNetworks: networks.as_objc_ptr()];
        let _: () = msg_send![&*req, setMerchantCapabilities: PK_MERCHANT_CAPABILITY_3DS];
        let _: () = msg_send![&*req, setPaymentSummaryItems: items.as_objc_ptr()];
        Ok(req)
    }
}

/// Presents an Apple Pay sheet for `request` on the UIKit main thread.
///
/// Must be called without holding `RuneView`'s `RefCell` borrow.
pub(super) unsafe fn present_payment(
    slot: Arc<WakeSlot>,
    id: u64,
    request: PaymentRequest,
) -> Result<ActivePayment, PaymentResult> {
    let plan = plan_apple_pay(&request).map_err(PaymentResult::Failed)?;
    let Some(ctrl_cls) = lookup_class(c"PKPaymentAuthorizationController") else {
        return Err(PaymentResult::Failed(
            "PKPaymentAuthorizationController is unavailable".into(),
        ));
    };
    autoreleasepool(|| {
        // SAFETY: caller guarantees the UIKit main thread; all ObjC objects are retained or
        // scoped to this autorelease pool.
        unsafe {
            let pk_req = build_pk_request(&plan).map_err(PaymentResult::Failed)?;
            let raw_ctrl: *mut AnyObject = {
                let alloc: *mut AnyObject = msg_send![ctrl_cls, alloc];
                msg_send![alloc, initWithPaymentRequest: pk_req.as_ptr()]
            };
            let Some(controller) = Retained::from_retained(raw_ctrl) else {
                return Err(PaymentResult::Failed(
                    "failed to create PKPaymentAuthorizationController".into(),
                ));
            };
            let shared = PaymentShared::new(id, slot);
            let Some(delegate) = alloc_init_with_ivars(
                payment_delegate_class(),
                PaymentDelegateIvars {
                    shared: Arc::clone(&shared),
                },
            ) else {
                return Err(PaymentResult::Failed(
                    "failed to create Apple Pay delegate".into(),
                ));
            };
            let _: () = msg_send![&*controller, setDelegate: delegate.as_ptr()];

            let shared_for_present = Arc::clone(&shared);
            let on_present: RcBlock<dyn Fn(BOOL) + 'static> =
                RcBlock::new(move |presented: BOOL| {
                    if !from_objc_bool(presented) {
                        shared_for_present.finish_with_fallback(PaymentResult::Failed(
                            "Apple Pay sheet could not be presented".into(),
                        ));
                    }
                });
            let _: () = msg_send![&*controller, presentWithCompletion: on_present.as_ptr()];
            Ok(ActivePayment {
                id,
                shared,
                _delegate: delegate,
                controller,
            })
        }
    })
}
