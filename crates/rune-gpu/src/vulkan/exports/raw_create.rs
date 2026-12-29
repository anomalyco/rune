//! External Vulkan instance/device creation callbacks (for example `XR_KHR_vulkan_enable2`),
//! physical-device wrapping, and serialized raw `VkQueue` access.

use core::any::Any;
use core::fmt;
use std::sync::Arc;

use crate::types::{
    Backends, DeviceDescriptor, DeviceKey, InstanceDescriptor, InstanceFlags, Label,
    RequestDeviceError,
};
use crate::vulkan::device::VulkanDevice;
use crate::vulkan::instance::{VulkanAdapter, VulkanInstance};
use crate::vulkan::sync::VulkanQueue;
use crate::vulkan::{VulkanError, lock_unpoison, vk_ffi as vk};

use super::surface::Queue;
use super::{Adapter, Device, Instance};

/// Error returned by [`Instance::new_with_vk_create`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VkCreateInstanceError {
    /// `desc.backends` did not include [`Backends::VULKAN`], or the active backend is `noop`.
    Unavailable(String),
    /// `max_api_version` was below Vulkan 1.0 (`vk::API_VERSION_1_0`).
    InvalidApiVersion(u32),
    /// Loading `libvulkan`, querying loader metadata, or creating the `VkInstance` failed.
    Vulkan {
        /// Raw `VkResult` when reported directly by Vulkan or the creation callback.
        code: Option<vk::Result>,
        /// Human-readable description of the failure.
        message: String,
    },
}

impl fmt::Display for VkCreateInstanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) => f.write_str(msg),
            Self::InvalidApiVersion(ver) => {
                write!(f, "max_api_version ({ver:#x}) must be at least Vulkan 1.0")
            }
            Self::Vulkan { message, .. } => f.write_str(message),
        }
    }
}

impl core::error::Error for VkCreateInstanceError {}

impl From<VulkanError> for VkCreateInstanceError {
    fn from(err: VulkanError) -> Self {
        let code = match &err {
            VulkanError::Vulkan { code, .. } => Some(*code),
            VulkanError::DeviceLost => Some(vk::Result::ERROR_DEVICE_LOST),
            _ => None,
        };
        Self::Vulkan { code, message: err.to_string() }
    }
}

impl VulkanInstance {
    /// Loads `libvulkan`, builds Rune's `VkInstanceCreateInfo` (clamping `api_version` to at most
    /// `min(loader_version, 1.3, max_api_version)`), and delegates the final `vkCreateInstance`
    /// step to `create` (for example `xrCreateVulkanInstanceKHR`).
    ///
    /// Rune takes ownership of the returned `VkInstance` and calls `vkDestroyInstance` when the
    /// last handle referencing this instance drops. `keep_alive`, if provided, is dropped strictly
    /// after `vkDestroyInstance` (and before releasing Rune's `libvulkan` handle), so callers can
    /// retain an `XrInstance` or runtime loader for the full lifetime of all Vulkan children.
    ///
    /// # Safety
    /// On `Ok(handle)`, `create` must return a newly created, non-null `VkInstance` created
    /// through the supplied `vkGetInstanceProcAddr` from the supplied `VkInstanceCreateInfo`
    /// (preserving all requested extensions, flags, and `api_version`; additional runtime
    /// extensions/layers are permitted), using the default (`NULL`) allocator. The caller must not
    /// destroy `handle` itself.
    pub unsafe fn new_with_vk_create(
        flags: InstanceFlags,
        max_api_version: u32,
        keep_alive: Option<Box<dyn Any + Send + Sync>>,
        create: impl FnOnce(
            vk::PFN_vkGetInstanceProcAddr,
            &vk::InstanceCreateInfo,
        ) -> Result<vk::InstanceHandle, vk::Result>,
    ) -> Result<Self, VulkanError> {
        // SAFETY: caller upholds `create`'s ownership, allocator, and create-info contract.
        unsafe {
            Self::new_with_create_inner(
                flags,
                max_api_version,
                keep_alive,
                |entry, info, api_version, inst_exts| {
                    entry.create_instance_with(info, api_version, inst_exts, create)
                },
            )
        }
    }

    /// Probes a caller-supplied `VkPhysicalDevice` (for example from
    /// `xrGetVulkanGraphicsDevice2KHR`) into a [`VulkanAdapter`].
    ///
    /// Returns `Ok(None)` if `physical_device` is null, has no graphics queue family, or lacks
    /// Vulkan 1.1 / `VK_KHR_maintenance1`.
    ///
    /// # Safety
    /// If non-null, `physical_device` must be a valid `VkPhysicalDevice` belonging to this
    /// `VulkanInstance`.
    pub unsafe fn adapter_from_vk_physical_device(
        &self,
        physical_device: vk::PhysicalDevice,
    ) -> Result<Option<VulkanAdapter>, VulkanError> {
        if physical_device.is_null() {
            return Ok(None);
        }
        VulkanAdapter::probe(Arc::clone(&self.shared), physical_device)
    }
}

impl VulkanAdapter {
    /// Builds Rune's `VkDeviceCreateInfo` (including requested features and extension chains) and
    /// delegates the final `vkCreateDevice` step to `create` (for example
    /// `xrCreateVulkanDeviceKHR`).
    ///
    /// Rune takes ownership of the returned `VkDevice` and calls `vkDestroyDevice` when the last
    /// handle or GPU resource referencing it drops.
    ///
    /// # Safety
    /// On `Ok(handle)`, `create` must return a newly created, non-null `VkDevice` created for the
    /// supplied `VkPhysicalDevice` from the supplied `VkDeviceCreateInfo` (preserving Rune's
    /// requested queues, extensions, and features; additional runtime extensions/features are
    /// permitted), using the default (`NULL`) allocator. The caller must not destroy `handle`
    /// itself.
    pub unsafe fn open_with_vk_create(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
        create: impl FnOnce(
            vk::PFN_vkGetInstanceProcAddr,
            vk::PhysicalDevice,
            &vk::DeviceCreateInfo,
        ) -> Result<vk::DeviceHandle, vk::Result>,
    ) -> Result<(VulkanDevice, VulkanQueue), VulkanError> {
        let gipa = self.instance.entry.get_instance_proc_addr();
        // SAFETY: caller upholds `create`'s ownership, allocator, and create-info contract.
        unsafe {
            VulkanDevice::open_with_create(self, desc, true, |inst, phd, info, ver, exts| {
                inst.create_device_with(phd, info, ver, exts, |p, ci| create(gipa, p, ci))
            })
        }
    }
}

impl VulkanQueue {
    /// Runs `f` with Rune's raw graphics `VkQueue` while holding Rune's internal queue lock.
    ///
    /// This lock is **not** re-entrant: `f` must not call back into Rune queue submission,
    /// `wait_idle`, `with_vk_queue_locked`, or swapchain presentation/configuration on the same
    /// device, or it will deadlock.
    ///
    /// # Safety
    /// `f` must uphold Vulkan valid-usage rules for all operations performed on the `VkQueue` and
    /// must not assume exclusive queue access persists after `f` returns.
    pub unsafe fn with_vk_queue_locked<R>(&self, f: impl FnOnce(vk::Queue) -> R) -> R {
        let _guard = lock_unpoison(&self.shared.queue_lock);
        f(self.shared.graphics_queue)
    }
}

impl Instance {
    /// Creates a Vulkan [`Instance`] by letting `create` perform the final `vkCreateInstance` call
    /// over Rune's built `VkInstanceCreateInfo` (for example `xrCreateVulkanInstanceKHR` under
    /// `XR_KHR_vulkan_enable2`).
    ///
    /// `max_api_version` caps the requested Vulkan API version (alongside the loader's version and
    /// Vulkan 1.3). `keep_alive`, if provided, is dropped strictly after `vkDestroyInstance` (and
    /// before Rune releases its `libvulkan` handle), keeping an external runtime such as an
    /// `XrInstance` alive even when buffers or textures outlive the [`Instance`] and [`Device`].
    ///
    /// # Safety
    /// On `Ok(handle)`, `create` must return a newly created, non-null `VkInstance` created
    /// through the supplied `vkGetInstanceProcAddr` from the supplied `VkInstanceCreateInfo`
    /// (preserving all requested extensions, flags, and `api_version`; additional runtime
    /// extensions/layers are permitted), using the default (`NULL`) allocator. Rune owns and
    /// destroys `handle` on drop; the caller must not destroy it.
    pub unsafe fn new_with_vk_create(
        desc: InstanceDescriptor,
        max_api_version: u32,
        keep_alive: Option<Box<dyn Any + Send + Sync>>,
        create: impl FnOnce(
            vk::PFN_vkGetInstanceProcAddr,
            &vk::InstanceCreateInfo,
        ) -> Result<vk::InstanceHandle, vk::Result>,
    ) -> Result<Self, VkCreateInstanceError> {
        if !desc.backends.contains(Backends::VULKAN) {
            return Err(VkCreateInstanceError::Unavailable(
                "InstanceDescriptor::backends does not include Backends::VULKAN".to_owned(),
            ));
        }
        if max_api_version < vk::API_VERSION_1_0 {
            return Err(VkCreateInstanceError::InvalidApiVersion(max_api_version));
        }
        // SAFETY: caller upholds `create`'s ownership, allocator, and create-info contract.
        let raw = unsafe {
            VulkanInstance::new_with_vk_create(desc.flags, max_api_version, keep_alive, create)
        }?;
        Ok(Self { id: DeviceKey::next(), raw: Some(raw), init_error: None })
    }

    /// Returns the underlying loaded `vk::Instance`, or `None` if Vulkan was not loaded.
    #[must_use]
    pub fn try_raw_vk_instance(&self) -> Option<&vk::Instance> {
        self.raw.as_ref().map(VulkanInstance::raw)
    }

    /// Returns the loader's `vkGetInstanceProcAddr`, or `None` if Vulkan was not loaded.
    #[must_use]
    pub fn try_raw_vk_get_instance_proc_addr(&self) -> Option<vk::PFN_vkGetInstanceProcAddr> {
        self.raw.as_ref().map(|i| i.shared.entry.get_instance_proc_addr())
    }

    /// Wraps a caller-supplied `VkPhysicalDevice` (for example from
    /// `xrGetVulkanGraphicsDevice2KHR`) as an [`Adapter`].
    ///
    /// Returns `None` if this instance has no loaded Vulkan backend, `physical_device` is null,
    /// probing fails, or the device lacks a graphics queue family or Vulkan 1.1 /
    /// `VK_KHR_maintenance1`.
    ///
    /// # Safety
    /// If non-null, `physical_device` must be a valid `VkPhysicalDevice` belonging to this
    /// [`Instance`].
    #[must_use]
    pub unsafe fn adapter_from_vk_physical_device(
        &self,
        physical_device: vk::PhysicalDevice,
    ) -> Option<Adapter> {
        let inst = self.raw.as_ref()?;
        // SAFETY: caller guarantees `physical_device` belongs to `inst` when non-null.
        unsafe { inst.adapter_from_vk_physical_device(physical_device) }
            .ok()
            .flatten()
            .map(Adapter)
    }
}

impl Adapter {
    /// Returns the underlying `VkPhysicalDevice` handle.
    #[must_use]
    pub fn try_raw_physical_device(&self) -> Option<vk::PhysicalDevice> {
        Some(self.0.raw_physical_device())
    }

    /// Opens a [`Device`] and [`Queue`] by letting `create` perform the final `vkCreateDevice`
    /// call over Rune's built `VkDeviceCreateInfo` (for example `xrCreateVulkanDeviceKHR` under
    /// `XR_KHR_vulkan_enable2`).
    ///
    /// On device loss, Rune cannot recreate an externally-created device on its own; callers
    /// should rebuild through their runtime (see [`Device::is_externally_created_vk_device`]).
    ///
    /// # Safety
    /// On `Ok(handle)`, `create` must return a newly created, non-null `VkDevice` created for the
    /// supplied `VkPhysicalDevice` from the supplied `VkDeviceCreateInfo` (preserving Rune's
    /// requested queues, extensions, and features; additional runtime extensions/features are
    /// permitted), using the default (`NULL`) allocator. Rune owns and destroys `handle` on drop;
    /// the caller must not destroy it.
    pub unsafe fn request_device_with_vk_create(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
        create: impl FnOnce(
            vk::PFN_vkGetInstanceProcAddr,
            vk::PhysicalDevice,
            &vk::DeviceCreateInfo,
        ) -> Result<vk::DeviceHandle, vk::Result>,
    ) -> Result<(Device, Queue), RequestDeviceError> {
        let unsupported = desc.required_features - self.0.features();
        if !unsupported.is_empty() {
            return Err(RequestDeviceError::from_message(format!(
                "Vulkan device does not support required features: {unsupported:?}",
            )));
        }
        // SAFETY: caller upholds `create`'s ownership, allocator, and create-info contract.
        match unsafe { self.0.open_with_vk_create(desc, create) } {
            Ok((dev, queue)) => Ok((Device(dev, Arc::default()), Queue(queue))),
            Err(err) => Err(RequestDeviceError::from_message(err.to_string())),
        }
    }
}

impl Device {
    /// Whether this logical device was created via [`Adapter::request_device_with_vk_create`] and
    /// therefore must be recreated through the external runtime rather than directly by Rune after
    /// device loss.
    #[must_use]
    pub fn is_externally_created_vk_device(&self) -> bool {
        self.0.shared.externally_created
    }
}

impl Queue {
    /// Runs `f` with Rune's raw graphics `VkQueue` while holding Rune's internal queue lock,
    /// serializing external runtime calls (such as `xrBeginFrame`, `xrEndFrame`,
    /// `xrAcquireSwapchainImage`, and `xrReleaseSwapchainImage`) against Rune submissions and
    /// presents.
    ///
    /// Returns `None` only on the `noop` backend (where no `VkQueue` exists).
    ///
    /// This lock is **not** re-entrant: `f` must not call back into Rune queue submission,
    /// `wait_idle`, `with_vk_queue_locked`, or swapchain presentation/configuration on the same
    /// device, or it will deadlock.
    ///
    /// # Safety
    /// `f` must uphold Vulkan valid-usage rules for all operations performed on the `VkQueue` and
    /// must not assume exclusive queue access persists after `f` returns.
    pub unsafe fn with_vk_queue_locked<R>(&self, f: impl FnOnce(vk::Queue) -> R) -> Option<R> {
        // SAFETY: caller upholds Vulkan queue valid-usage and non-reentrancy.
        Some(unsafe { self.0.with_vk_queue_locked(f) })
    }
}
