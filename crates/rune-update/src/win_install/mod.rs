//! Windows per-user installation and resource-embedding module root (implemented in Phase C3).

#![forbid(unsafe_code)]

/// Identity metadata for a per-user Windows installation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductIdentity {
    pub app_name: String,
    pub version: String,
    pub companion_dll: Option<String>,
}
