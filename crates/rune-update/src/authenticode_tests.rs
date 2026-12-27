//! Unit tests for `authenticode` chain-status classification and policy gating.

#![forbid(unsafe_code)]

use std::path::Path;

use rune_win32::Win32::Security::Cryptography::{
    CERT_TRUST_CTL_IS_NOT_TIME_VALID, CERT_TRUST_IS_NOT_TIME_NESTED, CERT_TRUST_IS_NOT_TIME_VALID,
    CERT_TRUST_IS_OFFLINE_REVOCATION, CERT_TRUST_REVOCATION_STATUS_UNKNOWN,
};

use super::{CODE_SIGNING_EKU_OID, ChainDecision, classify_chain_status, verify_embedded_signer};
use crate::trust::WindowsPublisherPolicy;

const CERT_TRUST_IS_NOT_VALID_FOR_USAGE: u32 = 0x0000_0010;
const CERT_TRUST_IS_UNTRUSTED_ROOT: u32 = 0x0000_0020;

#[test]
fn code_signing_eku_oid_is_nul_terminated() {
    assert_eq!(&CODE_SIGNING_EKU_OID, b"1.3.6.1.5.5.7.3.3\0");
}

#[test]
fn classify_chain_status_requires_timestamp_check_for_time_errors_and_rejects_usage_errors() {
    assert_eq!(classify_chain_status(0), ChainDecision::Trusted);
    assert_eq!(
        classify_chain_status(
            CERT_TRUST_REVOCATION_STATUS_UNKNOWN | CERT_TRUST_IS_OFFLINE_REVOCATION
        ),
        ChainDecision::Trusted
    );

    for flag in [
        CERT_TRUST_IS_NOT_TIME_VALID,
        CERT_TRUST_IS_NOT_TIME_NESTED,
        CERT_TRUST_CTL_IS_NOT_TIME_VALID,
    ] {
        assert_eq!(
            classify_chain_status(flag),
            ChainDecision::NeedsTimestampCheck
        );
        assert_eq!(
            classify_chain_status(flag | CERT_TRUST_REVOCATION_STATUS_UNKNOWN),
            ChainDecision::NeedsTimestampCheck
        );
        assert_eq!(
            classify_chain_status(flag | CERT_TRUST_IS_NOT_VALID_FOR_USAGE),
            ChainDecision::Rejected
        );
    }

    assert_eq!(
        classify_chain_status(CERT_TRUST_IS_NOT_VALID_FOR_USAGE),
        ChainDecision::Rejected
    );
    assert_eq!(
        classify_chain_status(CERT_TRUST_IS_UNTRUSTED_ROOT),
        ChainDecision::Rejected
    );
}

#[test]
fn verify_embedded_signer_rejects_empty_policy_and_unsigned_file() {
    let missing = Path::new(r"C:\nonexistent\rune-update-missing-signer-test.exe");
    assert_eq!(
        verify_embedded_signer(missing, &WindowsPublisherPolicy::Disabled).unwrap(),
        None
    );
    assert!(verify_embedded_signer(missing, &WindowsPublisherPolicy::AnyOf(Vec::new())).is_err());
    assert!(
        verify_embedded_signer(
            missing,
            &WindowsPublisherPolicy::AnyOf(vec!["Example Corp".into()])
        )
        .is_err()
    );
}
