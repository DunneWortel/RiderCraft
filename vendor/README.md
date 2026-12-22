# Vendored crates

Patched copies of two crates.io packages, so that gpui renders through Vulkan
on Windows and Linux. Both are Apache-2.0; the originals are by the gpui authors.
`Cargo.toml` selects them with `[patch.crates-io]`.

## gpui_platform_windows 0.3.0

- The `d3d11` feature is replaced by `vulkan` (default), which uses `gpui_renderer_wgpu`.
- New `src/vulkan.rs`: the graphics session and window renderer on wgpu's Vulkan backend.
- `src/graphics.rs` exports those types, and refuses to compile without `vulkan`.
- `src/window.rs`: the font parameter conversion for Direct3D is gone, and a frame that
  presented nothing is rendered again.
- `src/direct_write.rs`: the font rendering parameters are visible to the new renderer. Subpixel glyphs are
  written as BGRA, the order the wgpu atlas takes.

## gpui_renderer_wgpu 0.3.0

- The wgpu instance is limited to the Vulkan backend: no OpenGL fallback.
- New `WgpuRenderer::set_font_rendering`, for the system's text gamma and contrast.
- Native wgpu features are cut to `std`, `vulkan` and `wgsl`.
- Development dependencies and benchmarks are removed.

## Updating

Copy the new release over the directory and apply the changes above again.
Keep both versions in step with the `gpui` version in `Cargo.lock`.
