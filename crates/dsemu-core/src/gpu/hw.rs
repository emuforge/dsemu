//! Hardware graphics backend interface and layered 2D/3D frame packet for `dsemu-core`.
//!
//! Keeps `dsemu-core` 100% safe Rust (`#![forbid(unsafe_code)]`) and independent of any
//! graphics API. When a hardware backend (such as `dsemu-vulkan`) is attached via
//! [`crate::Nds::run_frame_with_hw`], the CPU still executes the Geometry Engine (`Gpu3d`)
//! and per-scanline 2D engines (`Gpu2d`), while handing off latched 3D geometry, dirty
//! texture VRAM, and split Engine A/B 2D layers for upscaled GPU rasterization and
//! compositing.

use crate::gpu::gpu2d::{color_blend4, color_blend5, color_brightness_down, color_brightness_up};
use crate::gpu::gpu3d::Gpu3d;
use crate::gpu::vram::Vram;
use crate::gpu::{SCREEN_HEIGHT, SCREEN_PIXELS, SCREEN_WIDTH, expand_6bit_to_rgba};

/// Sentinel value placed into `Gpu2d::bg_obj_line` at BG0's priority during hardware
/// layer splitting. No 2D layer produces `0x40` without bit `0x80` set.
pub(crate) const SENTINEL_3D: u32 = 0x40FF_FFFF;

/// Mode bits (`(info >> 24) & 0x3`) for [`HwFrame2d::engine_a_3d_info`]: 3D is occluded or disabled.
pub const INFO_MODE_NONE: u32 = 0;
/// Mode bits: 3D is the top layer (`val1`), and `info & 0x003F_3F3F` is the 2D pixel behind it (`val2`).
pub const INFO_MODE_3D_OVER_2D: u32 = 1;
/// Mode bits: a 2D pixel (`info & 0x003F_3F3F`) alpha-blends over 3D using scanline `(eva, evb)`.
pub const INFO_MODE_2D_BLEND_3D: u32 = 2;
/// Mode bits: a bitmap sprite (`info & 0x003F_3F3F`) alpha-blends over 3D using `alpha = (info >> 26) & 0x1F`.
pub const INFO_MODE_OBJ_ALPHA_3D: u32 = 3;

/// Flag bit in [`HwFrame2d::engine_a_3d_info`] (Mode 1): 3D pixel blends over `under` (`color_blend5`).
pub const INFO_FLAG_BLEND_3D: u32 = 1 << 26;
/// Flag bit in [`HwFrame2d::engine_a_3d_info`] (Mode 1): 3D pixel receives scanline brightness effect.
pub const INFO_FLAG_BRIGHT_3D: u32 = 1 << 27;

/// Flag bit in [`HwFrame2d::engine_b`]: pixel comes from an un-occluded direct-color bitmap backed
/// by a captured VRAM bank (`ScanlineMeta::cap_bank_b`), eligible for hi-res GPU capture substitution.
pub const ENGINE_B_CAPTURE_BIT: u32 = 1 << 24;

/// Sentinel `bg0_hofs` value indicating 3D output is suppressed on this scanline (e.g. `abort_frame`).
pub const BG0_HOFS_DISABLED: i32 = i32::MIN;

/// Per-scanline 2D/3D compositor register snapshot (`#[repr(C)]`, 32 bytes for direct GPU upload).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanlineMeta {
    /// Signed 9-bit `BG0HOFS` scroll (`-256..=255`), or [`BG0_HOFS_DISABLED`] if 3D is suppressed.
    pub bg0_hofs: i32,
    /// Engine A `BLDCNT` register for this scanline.
    pub blend_cnt: u32,
    /// Packed `eva | (evb << 8) | (evy << 16)` on Engine A.
    pub eva_evb_evy: u32,
    /// Engine A `MASTER_BRIGHT` (zeroed when screens are off or Engine A is in mode 0).
    pub master_bright_a: u32,
    /// Engine B `MASTER_BRIGHT` (zeroed when screens are off or Engine B is in mode 0).
    pub master_bright_b: u32,
    /// Packed display/routing flags:
    /// - bit 0: `screens_enabled`
    /// - bit 1: `screen_swap` (`1` => Engine A on top, Engine B on bottom)
    /// - bits 2..=3: Engine A display mode (`0..=3`)
    /// - bit 4: Engine B display mode (`0..=1`)
    /// - bits 8..=11: Engine A LCDC direct VRAM bank (`0..=3`, or `0xF` if none)
    /// - bits 12..=15: Engine B direct-color bitmap VRAM bank (`0..=3`, or `0xF` if none)
    pub disp_flags: u32,
    /// Byte offset inside `cap_bank_b` for Engine B's direct-color bitmap BG (when `cap_bank_b < 4`).
    pub cap_b_offset: u32,
    /// Reserved for 32-byte alignment.
    pub reserved: u32,
}

impl ScanlineMeta {
    /// Returns whether `POWCNT1` bit 15 (`screen_swap`) places Engine A on the top screen.
    #[inline]
    #[must_use]
    pub const fn screen_swap(self) -> bool {
        (self.disp_flags & (1 << 1)) != 0
    }

    /// Returns Engine A's LCDC direct VRAM bank (`0..=3`) if active on this scanline.
    #[inline]
    #[must_use]
    pub const fn lcdc_bank_a(self) -> Option<u8> {
        let b = ((self.disp_flags >> 8) & 0xF) as u8;
        if b < 4 { Some(b) } else { None }
    }

    /// Returns Engine B's direct-color bitmap VRAM bank (`0..=3`) if active on this scanline.
    #[inline]
    #[must_use]
    pub const fn cap_bank_b(self) -> Option<u8> {
        let b = ((self.disp_flags >> 12) & 0xF) as u8;
        if b < 4 { Some(b) } else { None }
    }
}

/// Snapshot of an active `DISPCAPCNT` display capture for a frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwCaptureInfo {
    /// Destination LCDC VRAM bank (`0..=3`, banks A..D).
    pub dst_bank: u8,
    /// Destination starting byte offset inside `dst_bank` (`0`, `0x8000`, `0x10000`, or `0x18000`).
    pub dst_offset: u32,
    /// Capture width in pixels (`128` or `256`).
    pub width: u32,
    /// Capture height in pixels (`64`, `128`, or `192`).
    pub height: u32,
    /// True if Source A is raw 3D output (`DISPCAPCNT` bit 24 = 1); false if Engine A 2D+3D.
    pub src_a_is_3d: bool,
    /// Capture blend mode (`0` = Source A, `1` = Source B, `2`/`3` = Blend A+B).
    pub mode: u8,
    /// Source A blend factor (`0..=16`).
    pub eva: u8,
    /// Source B blend factor (`0..=16`).
    pub evb: u8,
    /// True if Source B comes from `DISP_MMEM_FIFO` instead of VRAM.
    pub src_b_is_fifo: bool,
    /// Source B LCDC VRAM bank (`0..=3`, or `0xFF` if unmapped/FIFO).
    pub src_b_bank: u8,
    /// Source B starting byte offset inside `src_b_bank`.
    pub src_b_offset: u32,
    /// `Vram::bank_cpu_gen[dst_bank]` recorded at capture start so the GPU can detect CPU overwrites.
    pub bank_cpu_gen: u32,
}

impl HwCaptureInfo {
    /// Builds capture metadata from `DISPCAPCNT`, Engine A `DISPCNT`, and current `Vram`.
    #[must_use]
    pub fn from_regs(capture_cnt: u32, disp_cnt_a: u32, vram: &Vram) -> Option<Self> {
        let dst_bank = ((capture_cnt >> 16) & 0x3) as u8;
        if (vram.map_lcdc & (1 << dst_bank)) == 0 {
            return None;
        }
        let sz = (capture_cnt >> 20) & 0x3;
        let (width, height) = if sz == 0 { (128, 128) } else { (256, 64 * sz) };
        let dst_offset = (((capture_cnt >> 18) & 0x3) << 14) * 2;
        let src_b_is_fifo = (capture_cnt & (1 << 25)) != 0;
        let (src_b_bank, src_b_offset) = if src_b_is_fifo {
            (0xFF, 0)
        } else {
            let b = ((disp_cnt_a >> 18) & 0x3) as u8;
            if (vram.map_lcdc & (1 << b)) != 0 {
                let off = if ((disp_cnt_a >> 16) & 0x3) != 2 {
                    (((capture_cnt >> 26) & 0x3) << 14) * 2
                } else {
                    0
                };
                (b, off)
            } else {
                (0xFF, 0)
            }
        };
        Some(Self {
            dst_bank,
            dst_offset,
            width,
            height,
            src_a_is_3d: (capture_cnt & (1 << 24)) != 0,
            mode: ((capture_cnt >> 29) & 0x3) as u8,
            eva: (capture_cnt & 0x1F).min(16) as u8,
            evb: ((capture_cnt >> 8) & 0x1F).min(16) as u8,
            src_b_is_fifo,
            src_b_bank,
            src_b_offset,
            bank_cpu_gen: vram.bank_cpu_gen[usize::from(dst_bank)],
        })
    }
}

/// Completed 2D layer buffers and per-scanline metadata handed to a hardware compositor.
#[derive(Clone)]
pub struct HwFrame2d {
    /// Engine A 256x192 18-bit RGB (`0x003F_3F3F`) displayed when 3D is transparent or occluded.
    pub engine_a_no3d: Box<[u32; SCREEN_PIXELS]>,
    /// Engine A 256x192 packed 3D compositing info (`RGB18 | mode/flags` in bits 24..31).
    pub engine_a_3d_info: Box<[u32; SCREEN_PIXELS]>,
    /// Engine B 256x192 18-bit RGB (`0x003F_3F3F`), plus [`ENGINE_B_CAPTURE_BIT`] in bit 24.
    pub engine_b: Box<[u32; SCREEN_PIXELS]>,
    /// Per-scanline compositing registers for scanlines `0..192`.
    pub scanlines: Box<[ScanlineMeta; SCREEN_HEIGHT]>,
    /// Scratch buffer receiving 1x 3D readback from the GPU on `DISPCAPCNT` frames only.
    pub capture_3d_1x: Box<[u32; SCREEN_PIXELS]>,
    /// Active display capture metadata for this frame, if `DISPCAPCNT` ran.
    pub capture: Option<HwCaptureInfo>,
}

impl Default for HwFrame2d {
    fn default() -> Self {
        Self::new()
    }
}

impl HwFrame2d {
    /// Allocates zeroed 2D layer buffers for hardware compositing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            engine_a_no3d: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
            engine_a_3d_info: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
            engine_b: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
            scanlines: vec![ScanlineMeta::default(); SCREEN_HEIGHT]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            capture_3d_1x: vec![0u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap(),
            capture: None,
        }
    }

    /// Resets per-frame buffers.
    pub fn reset(&mut self) {
        self.engine_a_no3d.fill(0);
        self.engine_a_3d_info.fill(0);
        self.engine_b.fill(0);
        self.scanlines.fill(ScanlineMeta::default());
        self.capture_3d_1x.fill(0);
        self.capture = None;
    }

    /// Reference 18-bit Engine A pixel composition (pre-`MASTER_BRIGHT`), matching the exact
    /// formula implemented in `dsemu-vulkan`'s 2D+3D compositor shader.
    ///
    /// `c3d` is an 18-bit packed 3D pixel (`R | G<<8 | B<<16 | A5<<24`, with `A5` in `0..=31`).
    #[inline]
    #[must_use]
    pub fn compose_engine_a_pixel(no3d: u32, info: u32, c3d: u32, meta: &ScanlineMeta) -> u32 {
        let mode = (info >> 24) & 0x3;
        let alpha3d = (c3d >> 24) & 0x1F;
        if mode == INFO_MODE_NONE || alpha3d == 0 {
            return no3d & 0x003F_3F3F;
        }
        let rgb3d = c3d & 0x003F_3F3F;
        let rgb2d = info & 0x003F_3F3F;
        match mode {
            INFO_MODE_3D_OVER_2D => {
                if (info & INFO_FLAG_BLEND_3D) != 0 {
                    color_blend5(rgb3d | (alpha3d << 24), rgb2d) & 0x003F_3F3F
                } else if (info & INFO_FLAG_BRIGHT_3D) != 0 {
                    let effect = (meta.blend_cnt >> 6) & 0x3;
                    let evy = (meta.eva_evb_evy >> 16) & 0x1F;
                    if effect == 2 {
                        color_brightness_up(rgb3d, evy, 0x8) & 0x003F_3F3F
                    } else if effect == 3 {
                        color_brightness_down(rgb3d, evy, 0x7) & 0x003F_3F3F
                    } else {
                        rgb3d
                    }
                } else {
                    rgb3d
                }
            }
            INFO_MODE_2D_BLEND_3D => {
                let eva = meta.eva_evb_evy & 0x1F;
                let evb = (meta.eva_evb_evy >> 8) & 0x1F;
                color_blend4(rgb2d, rgb3d, eva, evb) & 0x003F_3F3F
            }
            INFO_MODE_OBJ_ALPHA_3D => {
                let eva = (info >> 26) & 0x1F;
                let evb = 16u32.saturating_sub(eva);
                color_blend4(rgb2d, rgb3d, eva, evb) & 0x003F_3F3F
            }
            _ => no3d & 0x003F_3F3F,
        }
    }

    /// Applies `MASTER_BRIGHT` to an 18-bit packed RGB pixel.
    #[inline]
    #[must_use]
    pub fn apply_master_brightness_pixel(regval: u32, rgb18: u32) -> u32 {
        let mode = regval >> 14;
        let factor = (regval & 0x1F).min(16);
        if factor == 0 {
            return rgb18 & 0x003F_3F3F;
        }
        if mode == 1 {
            color_brightness_up(rgb18, factor, 0x0) & 0x003F_3F3F
        } else if mode == 2 {
            color_brightness_down(rgb18, factor, 0xF) & 0x003F_3F3F
        } else {
            rgb18 & 0x003F_3F3F
        }
    }

    /// Pure-Rust reference compositor turning split 2D layers + a 1x 3D framebuffer into
    /// `(top_rgba, bottom_rgba)` 256x192 framebuffers. Used to verify bit-exact parity
    /// against `SoftRenderer3d` in tests.
    #[must_use]
    pub fn compose_reference(
        &self,
        buf_3d: &[u32; SCREEN_PIXELS],
    ) -> (Box<[u32; SCREEN_PIXELS]>, Box<[u32; SCREEN_PIXELS]>) {
        let mut top: Box<[u32; SCREEN_PIXELS]> =
            vec![0xFF00_0000u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap();
        let mut bot: Box<[u32; SCREEN_PIXELS]> =
            vec![0xFF00_0000u32; SCREEN_PIXELS].into_boxed_slice().try_into().unwrap();

        for y in 0..SCREEN_HEIGHT {
            let meta = &self.scanlines[y];
            let row = y * SCREEN_WIDTH;
            let (dst_a, dst_b) = if meta.screen_swap() {
                (&mut top[row..row + SCREEN_WIDTH], &mut bot[row..row + SCREEN_WIDTH])
            } else {
                (&mut bot[row..row + SCREEN_WIDTH], &mut top[row..row + SCREEN_WIDTH])
            };

            for x in 0..SCREEN_WIDTH {
                let c3d = if meta.bg0_hofs == BG0_HOFS_DISABLED {
                    0
                } else {
                    let sx = x as i32 + meta.bg0_hofs;
                    if (0..SCREEN_WIDTH as i32).contains(&sx) {
                        buf_3d[row + sx as usize]
                    } else {
                        0
                    }
                };
                let comp_a = Self::compose_engine_a_pixel(
                    self.engine_a_no3d[row + x],
                    self.engine_a_3d_info[row + x],
                    c3d,
                    meta,
                );
                let bright_a = Self::apply_master_brightness_pixel(meta.master_bright_a, comp_a);
                dst_a[x] = expand_6bit_to_rgba(bright_a);

                let bright_b = Self::apply_master_brightness_pixel(
                    meta.master_bright_b,
                    self.engine_b[row + x] & 0x003F_3F3F,
                );
                dst_b[x] = expand_6bit_to_rgba(bright_b);
            }
        }

        (top, bot)
    }
}

/// Pluggable hardware graphics backend (implemented by `dsemu-vulkan`).
pub trait HwGraphicsBackend {
    /// Resets renderer state after a console reset or savestate load.
    fn reset(&mut self);

    /// Invoked at `VCOUNT == 215` HBlank when 3D geometry and texture VRAM are latched.
    ///
    /// `tex_vram_dirty` is true when `vram.flat_texture` or `vram.flat_tex_pal` changed
    /// since the previous frame.
    fn render_3d(&mut self, gpu3d: &Gpu3d, vram: &Vram, tex_vram_dirty: bool);

    /// Returns `true` when `dsemu-core` should compute `DISPCAPCNT` 1x 3D readback on the CPU
    /// using its built-in software 3D rasterizer instead of asking the backend to stall on a
    /// synchronous GPU readback (used by zero-import WebAssembly packet backends).
    fn uses_cpu_readback_3d(&self) -> bool {
        false
    }

    /// Invoked at `VCOUNT == 0` on `DISPCAPCNT` frames when CPU-visible VRAM needs the
    /// 1x 256x192 3D output (`R | G<<8 | B<<16 | A5<<24`, 6-bit RGB + 5-bit alpha).
    fn readback_3d_1x(&mut self, out: &mut [u32; SCREEN_PIXELS]);

    /// Invoked at frame end (`LCD_FINISH_FRAME`) with completed 2D split layers and
    /// scanline metadata for GPU compositing and presentation.
    fn finish_frame(&mut self, frame_2d: &HwFrame2d, vram: &Vram);
}
