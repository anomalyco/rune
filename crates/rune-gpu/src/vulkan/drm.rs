//! Pre-open Linux DRM device node identity query (`VK_EXT_physical_device_drm`).

use std::ffi::CString;

use crate::types::DrmNodeIds;

use super::instance::{VulkanAdapter, VulkanInstanceShared};
use super::vk_ffi as vk;

impl VulkanAdapter {
    /// Returns Linux DRM primary/render node `(major, minor)` IDs queried from
    /// `VK_EXT_physical_device_drm` during adapter enumeration, without opening a logical device.
    #[must_use]
    pub const fn drm_node_ids(&self) -> Option<DrmNodeIds> {
        self.drm_node_ids
    }
}

/// Converts a populated `VkPhysicalDeviceDrmPropertiesEXT` into [`DrmNodeIds`], returning `None`
/// when neither a primary nor a render node is advertised.
#[cfg(any(target_os = "linux", test))]
#[must_use]
fn drm_node_ids_from_props(drm: &vk::PhysicalDeviceDrmPropertiesEXT) -> Option<DrmNodeIds> {
    let primary = (drm.has_primary == vk::TRUE).then_some((drm.primary_major, drm.primary_minor));
    let render = (drm.has_render == vk::TRUE).then_some((drm.render_major, drm.render_minor));
    (primary.is_some() || render.is_some()).then_some(DrmNodeIds { primary, render })
}

/// Queries `VK_EXT_physical_device_drm` via core Vulkan 1.1 `vkGetPhysicalDeviceProperties2` on
/// Linux when both instance and device support Vulkan 1.1+ and the extension is advertised.
#[must_use]
pub(crate) fn query_drm_node_ids(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    device_api_version: u32,
    supported_extensions: &[CString],
) -> Option<DrmNodeIds> {
    #[cfg(target_os = "linux")]
    {
        if device_api_version < vk::API_VERSION_1_1
            || !supported_extensions
                .iter()
                .any(|e| e.as_c_str() == vk::EXT_PHYSICAL_DEVICE_DRM_NAME)
        {
            return None;
        }
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default();
        // SAFETY: `props2` and `drm` have valid Vulkan `s_type`/`p_next` headers on the stack,
        // and `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceProperties2` on
        // both the instance and `physical_device`.
        unsafe {
            vk::push_next(&mut props2, &mut drm);
            instance
                .raw
                .get_physical_device_properties2(physical_device, &mut props2);
        }
        drm_node_ids_from_props(&drm)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (instance, physical_device, device_api_version, supported_extensions);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_drm_properties_to_node_ids() {
        let empty = vk::PhysicalDeviceDrmPropertiesEXT::default();
        assert_eq!(drm_node_ids_from_props(&empty), None);

        let both = vk::PhysicalDeviceDrmPropertiesEXT {
            has_primary: vk::TRUE,
            has_render: vk::TRUE,
            primary_major: 226,
            primary_minor: 0,
            render_major: 226,
            render_minor: 128,
            ..Default::default()
        };
        assert_eq!(
            drm_node_ids_from_props(&both),
            Some(DrmNodeIds {
                primary: Some((226, 0)),
                render: Some((226, 128)),
            })
        );

        let render_only = vk::PhysicalDeviceDrmPropertiesEXT {
            has_render: vk::TRUE,
            render_major: 226,
            render_minor: 129,
            ..Default::default()
        };
        assert_eq!(
            drm_node_ids_from_props(&render_only),
            Some(DrmNodeIds {
                primary: None,
                render: Some((226, 129)),
            })
        );
    }
}