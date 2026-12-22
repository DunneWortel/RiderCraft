//! Chooses the renderer behind every window: Vulkan, through wgpu.

#[cfg(feature = "vulkan")]
pub(crate) use crate::vulkan::{VulkanRenderer as GraphicsRenderer, VulkanSession as GraphicsSession};

#[cfg(not(feature = "vulkan"))]
compile_error!("this vendored gpui_platform_windows only renders with the `vulkan` feature");

pub(crate) const WINDOWING_REQUIRES_VULKAN: &str =
    "Windows windowing requires the `vulkan` feature";
