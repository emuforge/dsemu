//! Vulkan 3D rasterizer and layered 2D/3D screen compositor for `dsemu`.
//!
//! Keeps `dsemu-core` 100% safe Rust and deterministic by implementing
//! [`dsemu_core::gpu::hw::HwGraphicsBackend`] out-of-core:
//! - Uber-shader 3D graphics pipeline compiled once at startup (no mid-game shader stutter).
//! - Upscaled 3D rasterization (`1x..=8x`), all 7 DS texture formats (including 4x4 compressed),
//!   nearest / bilinear / anisotropic 4x & 16x filtering, Z/W depth, shadow volumes, translucent
//!   polygon-ID stencil rules, 8-color edge marking, and 32-entry depth fog.
//! - GPU 2D+3D layered compositor preserving per-scanline `BG0HOFS`, window masking, DS 4/5-bit
//!   blending, `MASTER_BRIGHT`, and hi-res `DISPCAPCNT` dual-screen 3D capture substitution.
//! - GPU layout & presentation pass supporting Vertical, Horizontal, Hybrid Top, Hybrid Bottom,
//!   Top Only, Bottom Only, screen gap, optional FXAA, and Unix zero-copy `Screen::share`.
#![deny(unsafe_code)]

mod geometry;
#[cfg(any(target_os = "android", target_os = "macos"))]
mod pictures;
mod shaders;
mod share;
mod vulkan;

use std::fmt;

use dsemu_core::gpu::gpu3d::Gpu3d;
use dsemu_core::gpu::hw::{HwFrame2d, HwGraphicsBackend};
use dsemu_core::gpu::vram::Vram;
use dsemu_core::gpu::{SCREEN_PIXELS, ScreenLayout, ScreenRotation};

use crate::geometry::PackedFrame3d;
#[cfg(unix)]
pub use crate::share::{DmabufFrame, ExportedBuffer, SharedFrame};
use crate::vulkan::{PresentParams, VkContext};

/// Error returned by Vulkan initialization or rendering operations.
#[derive(Clone, Debug)]
pub struct Error {
    /// True if the Vulkan device was lost (`VK_ERROR_DEVICE_LOST`) and should be recreated.
    pub device_lost: bool,
    /// Human-readable error description.
    pub message: String,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Classification of a detected Vulkan device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    /// Discrete GPU (preferred for `Automatic`).
    Discrete,
    /// Integrated GPU (second choice for `Automatic`).
    Integrated,
    /// Other non-CPU hardware accelerator.
    Other,
    /// Software/CPU Vulkan implementation (such as llvmpipe).
    Cpu,
}

/// Summary of one available Vulkan device returned by [`enumerate_devices`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Vulkan physical device name.
    pub name: String,
    /// Device category.
    pub kind: DeviceKind,
    /// True if this is a CPU/software Vulkan device.
    pub is_cpu: bool,
    /// `VkPhysicalDeviceIDProperties::deviceUUID` (for matching `forge-app`'s OpenGL GPU).
    pub device_uuid: [u8; 16],
    /// `VkPhysicalDeviceIDProperties::driverUUID`.
    pub driver_uuid: [u8; 16],
}

/// 3D texture filtering mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextureFilter {
    /// Exact nearest-neighbor DS texel decoding.
    #[default]
    Nearest,
    /// Premultiplied-alpha bilinear filtering.
    Bilinear,
    /// In-shader 4x anisotropic filtering.
    Anisotropic4x,
    /// In-shader 16x anisotropic filtering.
    Anisotropic16x,
}

impl TextureFilter {
    pub(crate) const fn as_u32(self) -> u32 {
        match self {
            Self::Nearest => 0,
            Self::Bilinear => 1,
            Self::Anisotropic4x => 2,
            Self::Anisotropic16x => 3,
        }
    }
}

/// Live-switchable rendering options for [`VulkanRenderer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VulkanConfig {
    /// Internal 3D / screen compositor resolution multiplier (`1..=8`).
    pub render_scale: u32,
    /// 3D texture filtering mode.
    pub tex_filter: TextureFilter,
    /// Enable FXAA edge smoothing in the presentation pass.
    pub fxaa: bool,
}

impl Default for VulkanConfig {
    fn default() -> Self {
        Self { render_scale: 2, tex_filter: TextureFilter::Nearest, fxaa: false }
    }
}

/// Lists all Vulkan devices supporting graphics and compute queues.
pub fn enumerate_devices() -> Result<Vec<DeviceInfo>, Error> {
    vulkan::enumerate_devices()
}

/// Picks the best hardware (non-CPU) Vulkan device name for `Automatic` mode, if any exists.
#[must_use]
pub fn best_hardware_device(devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    devices
        .iter()
        .find(|d| d.kind == DeviceKind::Discrete)
        .or_else(|| devices.iter().find(|d| d.kind == DeviceKind::Integrated))
        .or_else(|| devices.iter().find(|d| !d.is_cpu))
}

#[derive(Clone, Copy, Debug, Default)]
struct CachedCapture {
    valid: bool,
    cpu_gen: u32,
}

/// Vulkan hardware renderer and layered 2D/3D screen compositor for `dsemu`.
pub struct VulkanRenderer {
    // Declared before `ctx` so shared buffers/semaphores drop before `VkContext` tears down.
    #[cfg(unix)]
    sharing: share::SharingRing,
    #[cfg(unix)]
    dmabuf: share::DmabufTarget,
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pictures: Option<pictures::Pictures>,
    ctx: VkContext,
    config: VulkanConfig,
    packed: PackedFrame3d,
    captures: [CachedCapture; 4],
    force_rerender_3d: bool,
    last_error: Option<Error>,
}

impl Drop for VulkanRenderer {
    fn drop(&mut self) {
        let _ = self.ctx.wait_all();
    }
}

impl VulkanRenderer {
    /// Opens a Vulkan renderer on `preferred_device` (or the best available GPU when `None`)
    /// with the given initial [`VulkanConfig`].
    pub fn new(preferred_device: Option<&str>, config: VulkanConfig) -> Result<Self, Error> {
        let scale = config.render_scale.clamp(1, 8);
        let ctx = VkContext::new(preferred_device, scale)?;
        #[cfg(unix)]
        let sharing = share::SharingRing::new(std::sync::Arc::clone(&ctx.dev));
        #[cfg(unix)]
        let dmabuf = share::DmabufTarget::new(std::sync::Arc::clone(&ctx.dev));
        #[cfg(any(target_os = "android", target_os = "macos"))]
        let pictures = pictures::Pictures::new(&ctx.dev);
        Ok(Self {
            ctx,
            #[cfg(any(target_os = "android", target_os = "macos"))]
            pictures,
            #[cfg(unix)]
            sharing,
            #[cfg(unix)]
            dmabuf,
            config: VulkanConfig { render_scale: scale, ..config },
            packed: PackedFrame3d::new(),
            captures: [CachedCapture::default(); 4],
            force_rerender_3d: true,
            last_error: None,
        })
    }

    /// Returns information about the active Vulkan physical device.
    #[must_use]
    pub fn device_info(&self) -> &DeviceInfo {
        &self.ctx.dev.device_info
    }

    /// Returns true if this Vulkan device supports Unix external memory/semaphore sharing.
    #[cfg(unix)]
    #[must_use]
    pub fn supports_sharing(&self) -> bool {
        self.ctx.dev.can_share()
    }

    /// Whether the system can show this GPU's pictures from where they are (Android and macOS).
    #[cfg(any(target_os = "android", target_os = "macos"))]
    #[must_use]
    pub const fn shows_pictures(&self) -> bool {
        self.pictures.is_some()
    }

    /// Renders the final composited layout into a picture that the system shows from where it is.
    /// `None` while all pictures are shown or wait to be.
    #[cfg(any(target_os = "android", target_os = "macos"))]
    pub fn present_picture(
        &mut self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
    ) -> Result<Option<forge_gpu_picture::Frame>, Error> {
        let size = self.output_dimensions_transformed(layout, gap, rotation);
        let params = PresentParams { layout, gap, rotation, swap_screens, fxaa: self.config.fxaa };
        let Some(pictures) = &mut self.pictures else {
            let message = "the GPU shares no pictures".into();
            return Err(Error { device_lost: false, message });
        };
        pictures.present(&mut self.ctx, params, size)
    }

    /// Returns true if this Vulkan device can export linear Linux DMA-BUF frames.
    #[cfg(unix)]
    #[must_use]
    pub fn supports_dmabuf(&self) -> bool {
        self.ctx.dev.can_export_dmabuf()
    }

    /// Returns the current [`VulkanConfig`].
    #[must_use]
    pub const fn config(&self) -> VulkanConfig {
        self.config
    }

    /// Updates rendering options live (rebuilding scale targets only if `render_scale` changed).
    pub fn set_config(&mut self, config: VulkanConfig) -> Result<(), Error> {
        let scale = config.render_scale.clamp(1, 8);
        let filter_changed = config.tex_filter != self.config.tex_filter;
        self.config = VulkanConfig { render_scale: scale, ..config };
        if self.ctx.set_scale(scale)? {
            self.captures = [CachedCapture::default(); 4];
            self.force_rerender_3d = true;
        } else if filter_changed {
            self.force_rerender_3d = true;
        }
        Ok(())
    }

    /// Takes and clears the most recent runtime Vulkan error encountered during a frame callback.
    pub fn take_error(&mut self) -> Option<Error> {
        self.last_error.take()
    }

    /// Returns the output dimensions `(width, height)` for `layout` and `gap` at the current scale.
    #[must_use]
    pub fn output_dimensions(&self, layout: ScreenLayout, gap: u32) -> (u32, u32) {
        self.output_dimensions_transformed(layout, gap, ScreenRotation::Deg0)
    }

    /// Returns the rotated output dimensions `(width, height)` for `layout`, `gap`, and `rotation`.
    #[must_use]
    pub fn output_dimensions_transformed(
        &self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
    ) -> (u32, u32) {
        layout.dimensions_scaled_rotated(gap, self.ctx.scale(), rotation)
    }

    /// Renders the final composited layout into an `RGBA8` pixel buffer `out`.
    pub fn present_pixels(
        &mut self,
        layout: ScreenLayout,
        gap: u32,
        out: &mut [u8],
    ) -> Result<(u32, u32), Error> {
        self.present_pixels_transformed(layout, gap, ScreenRotation::Deg0, false, out)
    }

    /// Renders the final composited layout with `rotation` and `swap_screens` into `out`.
    pub fn present_pixels_transformed(
        &mut self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
        out: &mut [u8],
    ) -> Result<(u32, u32), Error> {
        let params = PresentParams { layout, gap, rotation, swap_screens, fxaa: self.config.fxaa };
        self.ctx.present_to_pixels(params, out)
    }

    /// Renders the final composited layout directly into a zero-copy exported shared GPU buffer.
    #[cfg(unix)]
    pub fn present_shared(&mut self, layout: ScreenLayout, gap: u32) -> Result<SharedFrame, Error> {
        self.present_shared_transformed(layout, gap, ScreenRotation::Deg0, false)
    }

    /// Renders the final composited layout with `rotation` and `swap_screens` into a zero-copy
    /// exported shared GPU buffer.
    #[cfg(unix)]
    pub fn present_shared_transformed(
        &mut self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
    ) -> Result<SharedFrame, Error> {
        let (out_w, out_h) = self.output_dimensions_transformed(layout, gap, rotation);
        let needed_bytes = u64::from(out_w) * u64::from(out_h) * 4;
        let slot = self.sharing.acquire_slot(needed_bytes)?;
        let params = PresentParams { layout, gap, rotation, swap_screens, fxaa: self.config.fxaa };
        let size = self.ctx.present_to_shared_buffer(
            params,
            slot.buffer,
            slot.wait_sem,
            slot.signal_sem,
        )?;
        self.sharing.mark_shown(slot.slot_idx);
        Ok(SharedFrame {
            new_buffers: slot.new_buffers,
            id: slot.id,
            size,
            offset: 0,
            stride: size.0 * 4,
        })
    }

    /// Waits for GPU idle and releases shared buffer handles (call when disabling sharing).
    #[cfg(unix)]
    pub fn stop_sharing(&mut self) {
        let _ = self.ctx.wait_all();
        self.sharing.clear();
    }

    /// Renders the final composited layout with `rotation` and `swap_screens` directly into a
    /// linear 256-byte-stride Linux DMA-BUF ring for zero-copy hardware encoding.
    #[cfg(unix)]
    pub fn present_dmabuf_transformed(
        &mut self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
    ) -> Result<DmabufFrame, Error> {
        self.present_dmabuf_ring_transformed(layout, gap, rotation, swap_screens, |_| {})
    }

    /// Pipelined 3-slot DMA-BUF presentation invoking `wait_slot(id)` (`0` = all slots) before
    /// overwriting or reallocating a slot so streaming hosts can encode asynchronously.
    #[cfg(unix)]
    pub fn present_dmabuf_ring_transformed(
        &mut self,
        layout: ScreenLayout,
        gap: u32,
        rotation: ScreenRotation,
        swap_screens: bool,
        mut wait_slot: impl FnMut(u64),
    ) -> Result<DmabufFrame, Error> {
        let (out_w, out_h) = self.output_dimensions_transformed(layout, gap, rotation);
        let stride_pixels = out_w.next_multiple_of(64);
        let stride = stride_pixels * 4;
        let needed_bytes = u64::from(stride) * u64::from(out_h);
        if self.dmabuf.needs_realloc(needed_bytes) {
            wait_slot(0);
            let _ = self.ctx.wait_all();
            self.dmabuf.ensure_ring(needed_bytes)?;
        } else {
            wait_slot(self.dmabuf.next_slot_id());
        }
        let (id, target_buf, fd) = self.dmabuf.acquire_slot();
        let params = PresentParams { layout, gap, rotation, swap_screens, fxaa: self.config.fxaa };
        let size = self.ctx.present_to_dmabuf(params, target_buf, stride_pixels)?;
        Ok(DmabufFrame { id, fd, size, offset: 0, stride })
    }

    /// Waits for GPU idle and releases the exported DMA-BUF target.
    #[cfg(unix)]
    pub fn stop_dmabuf(&mut self) {
        let _ = self.ctx.wait_all();
        self.dmabuf.clear();
    }

    fn valid_capture_mask(&mut self, vram: &Vram) -> u32 {
        let mut mask = 0u32;
        for (bank, cap) in self.captures.iter_mut().enumerate() {
            if cap.valid {
                if vram.bank_cpu_gen[bank] == cap.cpu_gen {
                    mask |= 1u32 << bank;
                } else {
                    cap.valid = false;
                }
            }
        }
        mask
    }
}

impl HwGraphicsBackend for VulkanRenderer {
    fn reset(&mut self) {
        let _ = self.ctx.wait_all();
        self.captures = [CachedCapture::default(); 4];
        self.force_rerender_3d = true;
        self.last_error = None;
    }

    fn render_3d(&mut self, gpu3d: &Gpu3d, vram: &Vram, tex_vram_dirty: bool) {
        if gpu3d.render_frame_identical && !tex_vram_dirty && !self.force_rerender_3d {
            return;
        }
        self.force_rerender_3d = false;
        self.packed.pack(gpu3d, self.ctx.scale(), self.config.tex_filter);
        if let Err(e) = self.ctx.render_3d(&self.packed, vram, tex_vram_dirty) {
            self.last_error = Some(e);
        }
    }

    fn readback_3d_1x(&mut self, out: &mut [u32; SCREEN_PIXELS]) {
        if let Err(e) = self.ctx.readback_3d_1x(out) {
            self.last_error = Some(e);
            out.fill(0);
        }
    }

    fn finish_frame(&mut self, frame_2d: &HwFrame2d, vram: &Vram) {
        let valid_mask = self.valid_capture_mask(vram);
        let mut cap_dst_bank = 0xFFu32;
        let mut cap_flags = 0u32;

        if let Some(cap) = frame_2d.capture {
            // Track full-screen 256x192 captures at offset 0 for hi-res dual-screen 3D substitution.
            if cap.dst_bank < 4
                && cap.dst_offset == 0
                && cap.width == 256
                && cap.height == 192
                && cap.mode != 1
            {
                cap_dst_bank = u32::from(cap.dst_bank);
                let src_b_bank =
                    if cap.src_b_is_fifo || cap.src_b_bank >= 4 || cap.src_b_offset != 0 {
                        0xFu32
                    } else {
                        u32::from(cap.src_b_bank)
                    };
                cap_flags = u32::from(cap.src_a_is_3d)
                    | (u32::from(cap.mode) << 1)
                    | (u32::from(cap.eva) << 8)
                    | (u32::from(cap.evb) << 16)
                    | (src_b_bank << 24);
                self.captures[usize::from(cap.dst_bank)] =
                    CachedCapture { valid: true, cpu_gen: cap.bank_cpu_gen };
            } else if cap.dst_bank < 4 {
                self.captures[usize::from(cap.dst_bank)].valid = false;
            }
        }

        if let Err(e) = self.ctx.composite_2d(frame_2d, valid_mask, cap_dst_bank, cap_flags) {
            self.last_error = Some(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use dsemu_core::gpu::{Gpu, SCREEN_WIDTH, ScreenLayout};

    use super::*;

    fn run_two_frames_hw(gpu: &mut Gpu, hw: &mut VulkanRenderer) {
        for _ in 0..2 {
            let _ = gpu.start_frame_with_hw(1, false, Some(hw));
            for line in 0..263u32 {
                let _ = gpu.start_hblank_with_hw(line, Some(hw));
                if line < 262 {
                    let _ = gpu.start_scanline_with_hw(line + 1, Some(hw));
                }
            }
            gpu.finish_frame_with_hw(263, Some(hw));
        }
    }

    #[test]
    fn vulkan_renders_3d_triangle_2d_layering_and_hybrid_layout() {
        let devices = match enumerate_devices() {
            Ok(d) if !d.is_empty() => d,
            Ok(_) => {
                eprintln!("note: no Vulkan devices available; skipping Vulkan GPU test");
                return;
            }
            Err(e) => {
                eprintln!("note: Vulkan loader unavailable ({e}); skipping Vulkan GPU test");
                return;
            }
        };
        let preferred = best_hardware_device(&devices).map(|d| d.name.as_str());
        let mut vk = VulkanRenderer::new(
            preferred,
            VulkanConfig { render_scale: 2, tex_filter: TextureFilter::Nearest, fxaa: false },
        )
        .expect("VulkanRenderer should initialize on available Vulkan device");

        let mut gpu = Gpu::new();
        // Enable LCD, Engine A, 3D render/geometry, Engine B, ScreenSwap (Engine A on top).
        gpu.set_power_cnt((1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 9) | (1 << 15));
        // Engine A: mode 0, BG0 3D (bit 3), BG0 enable (bit 8), regular display (bit 16).
        gpu.write_engine_a_32(0x0400_0000, (1 << 3) | (1 << 8) | (1 << 16));
        // Engine B: regular display with pure red backdrop.
        gpu.gpu2d_b.write32(0x0400_1000, 1 << 16);
        gpu.vram.write_palette16(0x400, 0x001F);

        // 3D clear: solid blue (B=31, alpha=31).
        gpu.gpu3d.write32(0x0400_0350, (31 << 10) | (31 << 16));
        gpu.gpu3d.write32(0x0400_0354, 0x7FFF);
        gpu.gpu3d.write32(0x0400_0580, (255 << 16) | (191 << 24));
        gpu.gpu3d.write32(0x0400_0440, 0);
        gpu.gpu3d.write32(0x0400_0454, 0);
        gpu.gpu3d.write32(0x0400_0440, 1);
        gpu.gpu3d.write32(0x0400_0454, 0);
        gpu.gpu3d.write32(0x0400_04A4, (3 << 6) | (31 << 16));
        gpu.gpu3d.write32(0x0400_0500, 0);
        gpu.gpu3d.write32(0x0400_0480, 31 << 5); // green
        gpu.gpu3d.write32(
            0x0400_048C,
            ((-0x0800i16 as u16) as u32) | (((-0x0800i16 as u16) as u32) << 16),
        );
        gpu.gpu3d.write32(0x0400_048C, 0);
        gpu.gpu3d.write32(0x0400_048C, 0x0800u32 | (((-0x0800i16 as u16) as u32) << 16));
        gpu.gpu3d.write32(0x0400_048C, 0);
        gpu.gpu3d.write32(0x0400_048C, 0x0800u32 << 16);
        gpu.gpu3d.write32(0x0400_048C, 0);
        gpu.gpu3d.write32(0x0400_0504, 0);
        gpu.gpu3d.write32(0x0400_0540, 0);
        let _ = gpu.gpu3d.run(10_000);

        run_two_frames_hw(&mut gpu, &mut vk);
        assert!(vk.take_error().is_none(), "unexpected Vulkan runtime error");

        // 1. Verify Vertical 2x layout (512x768).
        let (vw, vh) = vk.output_dimensions(ScreenLayout::Vertical, 0);
        assert_eq!((vw, vh), (512, 768));
        let mut buf = vec![0u8; (vw * vh * 4) as usize];
        vk.present_pixels(ScreenLayout::Vertical, 0, &mut buf).expect("present Vertical 2x");
        // Top-left corner (0,0) = clear blue (0, 0, 255, 255).
        assert_eq!(&buf[0..4], &[0, 0, 255, 255]);
        // Center of top screen (256, 192) = green triangle (0, 255, 0, 255).
        let center_off = ((192 * vw + 256) * 4) as usize;
        assert_eq!(&buf[center_off..center_off + 4], &[0, 255, 0, 255]);
        // Bottom screen pixel (10, 384 + 10) = Engine B red backdrop (251, 0, 0, 255).
        let bot_off = (((384 + 10) * vw + 10) * 4) as usize;
        assert_eq!(&buf[bot_off..bot_off + 4], &[251, 0, 0, 255]);

        // 2. Verify HybridTop layout draws Top screen twice (big left + small top-right) + Bottom right.
        let (hw_w, hw_h) = vk.output_dimensions(ScreenLayout::HybridTop, 0);
        assert_eq!((hw_w, hw_h), (1024, 576));
        let mut hbuf = vec![0u8; (hw_w * hw_h * 4) as usize];
        vk.present_pixels(ScreenLayout::HybridTop, 0, &mut hbuf).expect("present HybridTop");
        // Big left top screen center (384, 288) = green triangle.
        let big_center = ((288 * hw_w + 384) * 4) as usize;
        assert_eq!(&hbuf[big_center..big_center + 4], &[0, 255, 0, 255]);
        // Small top-right screen center (768 + 128, 96 + 96) = green triangle drawn a second time!
        let small_top_center = (((96 + 96) * hw_w + (768 + 128)) * 4) as usize;
        assert_eq!(&hbuf[small_top_center..small_top_center + 4], &[0, 255, 0, 255]);
        // Small bottom-right screen pixel (768 + 10, 288 + 10) = red Engine B.
        let small_bot = (((288 + 10) * hw_w + (768 + 10)) * 4) as usize;
        assert_eq!(&hbuf[small_bot..small_bot + 4], &[251, 0, 0, 255]);

        // 3. Verify 90 deg CW rotation and swap screens in Vulkan present.comp.
        let (rw, rh) =
            vk.output_dimensions_transformed(ScreenLayout::Vertical, 0, ScreenRotation::Deg90);
        assert_eq!((rw, rh), (768, 512));
        let mut rbuf = vec![0u8; (rw * rh * 4) as usize];
        vk.present_pixels_transformed(
            ScreenLayout::Vertical,
            0,
            ScreenRotation::Deg90,
            false,
            &mut rbuf,
        )
        .expect("present Vertical 2x 90 deg CW");
        // Under 90 deg CW: Bottom (red) is on the left (x=0..384), Top (blue + green triangle) on the right (x=384..768).
        let rot_left_bot = ((256 * rw + 100) * 4) as usize;
        assert_eq!(&rbuf[rot_left_bot..rot_left_bot + 4], &[251, 0, 0, 255]);
        // Top-left of unrotated Top (0, 0) rotates to (767, 0) = blue.
        let rot_top_corner = (767 * 4) as usize;
        assert_eq!(&rbuf[rot_top_corner..rot_top_corner + 4], &[0, 0, 255, 255]);
        // Center of unrotated Top (256, 192) rotates to (767 - 192, 256) = (575, 256) = green triangle.
        let rot_tri_center = ((256 * rw + 575) * 4) as usize;
        assert_eq!(&rbuf[rot_tri_center..rot_tri_center + 4], &[0, 255, 0, 255]);

        // Swapped Vertical 0 deg: Bottom (red) on top half, Top (green center) on bottom half.
        let mut sbuf = vec![0u8; (vw * vh * 4) as usize];
        vk.present_pixels_transformed(
            ScreenLayout::Vertical,
            0,
            ScreenRotation::Deg0,
            true,
            &mut sbuf,
        )
        .expect("present Vertical 2x swapped");
        let swap_top_half = ((10 * vw + 10) * 4) as usize;
        assert_eq!(&sbuf[swap_top_half..swap_top_half + 4], &[251, 0, 0, 255]);
        let swap_bot_tri = (((384 + 192) * vw + 256) * 4) as usize;
        assert_eq!(&sbuf[swap_bot_tri..swap_bot_tri + 4], &[0, 255, 0, 255]);

        // 4. Verify live FXAA + 4x resize works cleanly.
        vk.set_config(VulkanConfig {
            render_scale: 4,
            tex_filter: TextureFilter::Anisotropic4x,
            fxaa: true,
        })
        .expect("live config switch to 4x + Aniso4x + FXAA");
        run_two_frames_hw(&mut gpu, &mut vk);
        let (w4, h4) = vk.output_dimensions(ScreenLayout::TopOnly, 0);
        assert_eq!((w4, h4), (SCREEN_WIDTH as u32 * 4, 192 * 4));
        let mut buf4 = vec![0u8; (w4 * h4 * 4) as usize];
        vk.present_pixels(ScreenLayout::TopOnly, 0, &mut buf4).expect("present 4x FXAA");
        let c4 = (((192 * 2) * w4 + (SCREEN_WIDTH as u32 * 2)) * 4) as usize;
        assert_eq!(&buf4[c4..c4 + 4], &[0, 255, 0, 255]);
    }

    #[test]
    fn vulkan_translucent_same_poly_id_rejection_and_capture_dual_screen() {
        let devices = match enumerate_devices() {
            Ok(d) if !d.is_empty() => d,
            _ => return,
        };
        let preferred = best_hardware_device(&devices).map(|d| d.name.as_str());
        let mut vk = VulkanRenderer::new(
            preferred,
            VulkanConfig { render_scale: 2, tex_filter: TextureFilter::Nearest, fxaa: false },
        )
        .expect("VulkanRenderer init");

        let mut gpu = Gpu::new();
        gpu.set_power_cnt((1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 9) | (1 << 15));
        // Map Bank C (index 2) to LCDC for DISPCAPCNT capture.
        gpu.vram.map_vram_cd(2, 0x80);
        // Engine A: mode 0, BG0 3D, regular display.
        gpu.write_engine_a_32(0x0400_0000, (1 << 3) | (1 << 8) | (1 << 16));
        // Enable 3D alpha blending (DISP3DCNT bit 3).
        gpu.gpu3d.write16(0x0400_0060, 1 << 3);
        // Clear color: solid black (alpha=31).
        gpu.gpu3d.write32(0x0400_0350, 31 << 16);
        gpu.gpu3d.write32(0x0400_0354, 0x7FFF);
        gpu.gpu3d.write32(0x0400_0580, (255 << 16) | (191 << 24));
        gpu.gpu3d.write32(0x0400_0440, 0);
        gpu.gpu3d.write32(0x0400_0454, 0);
        gpu.gpu3d.write32(0x0400_0440, 1);
        gpu.gpu3d.write32(0x0400_0454, 0);

        // Two overlapping translucent red triangles with SAME poly_id = 5, alpha = 15 (~50% red).
        // Because both share poly_id = 5, the second MUST NOT double-blend over the first!
        for _ in 0..2 {
            gpu.gpu3d.write32(0x0400_04A4, (3 << 6) | (15 << 16) | (5 << 24));
            gpu.gpu3d.write32(0x0400_0500, 0);
            gpu.gpu3d.write32(0x0400_0480, 31); // pure red
            gpu.gpu3d.write32(
                0x0400_048C,
                ((-0x0C00i16 as u16) as u32) | (((-0x0C00i16 as u16) as u32) << 16),
            );
            gpu.gpu3d.write32(0x0400_048C, 0);
            gpu.gpu3d.write32(0x0400_048C, 0x0C00u32 | (((-0x0C00i16 as u16) as u32) << 16));
            gpu.gpu3d.write32(0x0400_048C, 0);
            gpu.gpu3d.write32(0x0400_048C, 0x0C00u32 << 16);
            gpu.gpu3d.write32(0x0400_048C, 0);
            gpu.gpu3d.write32(0x0400_0504, 0);
        }
        gpu.gpu3d.write32(0x0400_0540, 0);
        let _ = gpu.gpu3d.run(20_000);

        // Frame 1 latches 3D geometry at VBlank and renders it at line 215.
        let run_one = |gpu: &mut Gpu, hw: &mut VulkanRenderer| {
            let _ = gpu.start_frame_with_hw(1, false, Some(hw));
            for line in 0..263u32 {
                let _ = gpu.start_hblank_with_hw(line, Some(hw));
                if line < 262 {
                    let _ = gpu.start_scanline_with_hw(line + 1, Some(hw));
                }
            }
            gpu.finish_frame_with_hw(263, Some(hw));
        };
        run_one(&mut gpu, &mut vk);
        // Arm DISPCAPCNT before Frame 2 to capture the rendered 256x192 3D output into Bank C (dstbank=2).
        gpu.capture_cnt = (1 << 31) | (1 << 24) | (3 << 20) | (2 << 16);
        run_one(&mut gpu, &mut vk);
        assert!(vk.take_error().is_none());

        let (w, h) = vk.output_dimensions(ScreenLayout::TopOnly, 0);
        let mut buf = vec![0u8; (w * h * 4) as usize];
        vk.present_pixels(ScreenLayout::TopOnly, 0, &mut buf).expect("present translucent");
        let c = (((h / 2) * w + (w / 2)) * 4) as usize;
        let r = buf[c];
        // ~50% red (120..=140); if double-blended it would be ~75% (~190)!
        assert!((110..=145).contains(&r), "expected single ~50% translucent blend, got R={r}");

        // Verify DISPCAPCNT wrote non-zero RGB555 pixels into CPU-visible VRAM Bank C!
        let mid_vram = (96 * 256 + 128) * 2;
        let cap_px =
            u16::from_le_bytes([gpu.vram.banks[2][mid_vram], gpu.vram.banks[2][mid_vram + 1]]);
        assert!(
            (cap_px & 0x8000) != 0 && (cap_px & 0x1F) >= 10,
            "expected captured red pixel in Bank C, got {cap_px:#06x}"
        );

        #[cfg(unix)]
        if vk.supports_sharing() {
            let shared = vk
                .present_shared(ScreenLayout::HybridTop, 0)
                .expect("present_shared should export 3 buffers");
            assert_eq!(shared.new_buffers.len(), 3);
            assert_eq!(shared.size, (1024, 576));
            vk.stop_sharing();
        }
        #[cfg(unix)]
        if vk.supports_dmabuf() {
            let dmabuf = vk
                .present_dmabuf_transformed(ScreenLayout::HybridTop, 0, ScreenRotation::Deg0, false)
                .expect("present_dmabuf_transformed should export linear DMA-BUF");
            assert!(dmabuf.fd >= 0);
            assert_eq!(dmabuf.size, (1024, 576));
            assert_eq!(dmabuf.stride % 256, 0);
            vk.stop_dmabuf();
        }
    }

    #[test]
    fn embedded_spirv_shaders_have_valid_magic() {
        for spv in [
            shaders::CLEAR3D_VERT,
            shaders::CLEAR3D_FRAG,
            shaders::POLY3D_VERT,
            shaders::POLY3D_FRAG,
            shaders::POST3D_VERT,
            shaders::POST3D_FRAG,
            shaders::COMPOSITE2D_COMP,
            shaders::PRESENT_COMP,
        ] {
            let words = shaders::spirv_words(spv);
            assert!(!words.is_empty());
            assert_eq!(words[0], 0x0723_0203, "invalid SPIR-V magic word");
        }
    }
}
