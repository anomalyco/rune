//! Pipeline cache constructors for [`Device`].

use std::sync::Arc;

use crate::types::{Label, PipelineCacheDescriptor};

use super::Device;
use super::resources::{self, PipelineCache};

impl Device {
    /// Creates an empty pipeline cache with no initial serialized bytes.
    ///
    /// Safe for `#![forbid(unsafe_code)]` callers because `initialDataSize` is zero and no
    /// caller-supplied bytes reach `vkCreatePipelineCache`. Reloading persisted bytes remains on
    /// [`Self::create_pipeline_cache`] because headers and unkeyed checksums cannot prevent
    /// crafted bytes from violating Vulkan's `pInitialData` validity requirements.
    #[must_use]
    pub fn create_empty_pipeline_cache(&self, _label: Label<'_>) -> PipelineCache {
        match self.0.create_pipeline_cache(None) {
            Ok(c) => PipelineCache { raw: Some(Arc::new(c)) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                PipelineCache { raw: None }
            }
        }
    }

    /// # Safety
    /// Caller guarantees serialized cache bytes came from a trusted source (header is validated).
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        match self.0.create_pipeline_cache(desc.data) {
            Ok(c) => PipelineCache { raw: Some(Arc::new(c)) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                PipelineCache { raw: None }
            }
        }
    }
}
