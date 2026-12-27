//! Pure-Rust release packaging helpers: macOS `Info.plist` XML generation and deterministic
//! Ed25519-signed `schema: 1` `latest.json` manifest assembly.

#![forbid(unsafe_code)]

pub mod bundle_receipt;
pub mod manifest;
pub mod plist;
pub mod publish;

pub use bundle_receipt::{
    BundleReceiptArtifact, BundleReceiptDoc, BundleReceiptPatch, FromBundleSpec, IngestedBundleReceipt,
    ingest_bundle_specs, load_bundle_receipt, parse_bundle_receipt_str, parse_from_bundle_spec,
};
pub use manifest::{
    DeltaArtifactInput, Ed25519Keypair, ManifestBuildInput, TargetArtifactInput,
    build_and_sign_manifest, generate_keypair, sha256_checksum, sha256_checksum_with_digest,
    sha256_reader, sha256_reader_with_digest,
};
pub use plist::{DocumentType, InfoPlist, UrlScheme, escape_xml, render_info_plist};
pub use publish::{
    CommandUploader, PublishReport, PublishRequest, UploadItem, Uploader, VerifyMode,
    publish_release,
};
