//! Vulkan presentation for gpui windows, in place of upstream's D3D11 renderer.

use std::{cell::RefCell, num::NonZeroIsize, rc::Rc, sync::Arc};

use anyhow::{Context as _, Result};
use gpui::{DevicePixels, GpuSpecs, PlatformAtlas, Scene, Size, WindowBackgroundAppearance};
use gpui_renderer_wgpu::{GpuContext, WgpuRenderer, WgpuSurfaceConfig, wgpu};
use raw_window_handle as rwh;
use windows::Win32::{Foundation::HWND, Foundation::RECT, UI::WindowsAndMessaging::GetClientRect};

use crate::direct_write::FontRenderingParams;

/// The GPU context shared by every window. The first window creates it.
#[derive(Clone)]
pub(crate) struct VulkanSession {
    context: GpuContext,
}

impl VulkanSession {
    pub(crate) fn new(_disable_direct_composition: bool) -> Result<Self> {
        Ok(Self {
            context: Rc::new(RefCell::new(None)),
        })
    }

    /// wgpu reports device loss to each renderer, which recovers in `draw`, so
    /// the vsync thread has nothing to watch.
    pub(crate) fn device_monitor(
        &self,
        _on_recovered: impl Fn(&Self) + Send + 'static,
    ) -> fn() -> Result<()> {
        || Ok(())
    }

    pub(crate) fn recover_renderer(&self, _renderer: &mut VulkanRenderer) -> Result<()> {
        Ok(())
    }

    pub(crate) fn same_session(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.context, &other.context)
    }

    /// A Vulkan swapchain presents to the HWND itself.
    pub(crate) fn uses_direct_composition(&self) -> bool {
        false
    }

    pub(crate) fn create_renderer(
        &self,
        hwnd: HWND,
        font_params: &'static FontRenderingParams,
    ) -> Result<VulkanRenderer> {
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &mut client) }?;
        let window = RawWindow(NonZeroIsize::new(hwnd.0 as isize).context("null HWND")?);
        let config = WgpuSurfaceConfig {
            size: Size {
                width: DevicePixels((client.right - client.left).max(1)),
                height: DevicePixels((client.bottom - client.top).max(1)),
            },
            transparent: false,
            // The platform paces frames with its own vsync thread. FIFO would
            // block the UI thread for a second vsync on top of that.
            preferred_present_mode: Some(wgpu::PresentMode::Mailbox),
        };
        let renderer = WgpuRenderer::new(self.context.clone(), &window, config, None)
            .context("creating the Vulkan renderer")?;
        let mut this = VulkanRenderer {
            renderer,
            window,
            font_params,
        };
        this.apply_font_params();
        Ok(this)
    }
}

pub(crate) struct VulkanRenderer {
    renderer: WgpuRenderer,
    window: RawWindow,
    font_params: &'static FontRenderingParams,
}

impl VulkanRenderer {
    fn apply_font_params(&mut self) {
        let params = self.font_params;
        self.renderer.set_subpixel_layout(params.is_bgr);
        self.renderer.set_font_rendering(
            params.gamma_ratios,
            params.grayscale_enhanced_contrast,
            params.subpixel_enhanced_contrast,
        );
    }

    pub(crate) fn resize(&mut self, size: Size<DevicePixels>) {
        self.renderer.update_drawable_size(size);
    }

    pub(crate) fn mark_drawable(&mut self) {}

    /// Returns false when nothing reached the screen and the scene has to be
    /// rebuilt: the swapchain was reconfigured, or the device was replaced.
    pub(crate) fn draw(
        &mut self,
        scene: &Scene,
        background: WindowBackgroundAppearance,
    ) -> Result<bool> {
        if self.renderer.device_lost() {
            self.renderer
                .recover(&self.window)
                .context("recovering the Vulkan device")?;
            self.apply_font_params();
            return Ok(false);
        }
        self.renderer
            .update_transparency(background != WindowBackgroundAppearance::Opaque);
        Ok(self.renderer.draw(scene) && !self.renderer.needs_redraw())
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn render_to_image(
        &mut self,
        _scene: &Scene,
        _background: WindowBackgroundAppearance,
    ) -> Result<image::RgbaImage> {
        anyhow::bail!("render_to_image is not supported by the Vulkan window renderer")
    }

    pub(crate) fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.renderer.sprite_atlas().clone()
    }

    pub(crate) fn gpu_specs(&self) -> Result<GpuSpecs> {
        self.renderer.gpu_specs().context("the GPU device is gone")
    }
}

#[derive(Clone, Copy, Debug)]
struct RawWindow(NonZeroIsize);

impl rwh::HasWindowHandle for RawWindow {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let mut handle = rwh::Win32WindowHandle::new(self.0);
        handle.hinstance = NonZeroIsize::new(crate::window::get_module_handle().0 as isize);
        // The renderer is owned by the window state, dropped before the HWND goes.
        Ok(unsafe { rwh::WindowHandle::borrow_raw(handle.into()) })
    }
}

impl rwh::HasDisplayHandle for RawWindow {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::windows())
    }
}
